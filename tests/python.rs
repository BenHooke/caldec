//! Python: symbol extraction, imports and calls, and resolution into the graph.

use caldec::graph;
use caldec::lang::{Parsed, adapter_for};
use caldec::project::Project;
use caldec::query::{self, Index, Opts, Target};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn parse_at(path: &str, src: &str) -> Parsed {
    let parsed = adapter_for(path)
        .expect("adapter")
        .parse(path, src.as_bytes())
        .unwrap();
    assert!(parsed.error_lines.is_empty(), "syntax errors in {src}");
    parsed
}

fn parse(src: &str) -> Parsed {
    parse_at("pkg/mod.py", src)
}

/// (kind, name, signature, exported)
fn symbols(src: &str) -> Vec<(&'static str, String, String, bool)> {
    parse(src)
        .symbols
        .into_iter()
        .map(|s| (s.kind.code(), s.name, s.signature, s.exported))
        .collect()
}

fn s(
    kind: &'static str,
    name: &str,
    sig: &str,
    exported: bool,
) -> (&'static str, String, String, bool) {
    (kind, name.into(), sig.into(), exported)
}

#[test]
fn adapter_handles_py_and_pyi() {
    assert_eq!(adapter_for("a/b.py").unwrap().name(), "python");
    assert_eq!(adapter_for("a/b.pyi").unwrap().name(), "python");
}

#[test]
fn definitions_members_and_attributes() {
    let src = r#"
"""Module docstring."""
from enum import Enum

MAX_ITEMS = 10
_cache: dict[str, int] = {}
type Pair = tuple[int, int]

class Color(Enum):
    RED = 1

@dataclass
class Repo(Base, metaclass=Meta):
    """A repo."""
    name: str = "x"

    def __init__(self, store: Store, limit: int = 3):
        self.store = store
        self.limit = limit
        self._items: list[str] = []

    @property
    def size(self) -> int:
        return len(self._items)

    @size.setter
    def size(self, value):
        pass

    async def fetch(self, id: int) -> "Item | None":
        return None

    def _private(self): ...

def helper(x, *args, **kwargs):
    def inner():
        pass
    return inner

if TYPE_CHECKING:
    def typed_only() -> None: ...
"#;
    assert_eq!(
        symbols(src),
        vec![
            s("var", "MAX_ITEMS", "MAX_ITEMS = 10", true),
            s("var", "_cache", "_cache: dict[str, int] = {}", false),
            s("type", "Pair", "type Pair = tuple[int, int]", true),
            s("enum", "Color", "class Color(Enum)", true),
            s("field", "Color.RED", "RED = 1", true),
            s(
                "class",
                "Repo",
                "@dataclass class Repo(Base, metaclass=Meta)",
                true
            ),
            s("field", "Repo.name", "name: str = \"x\"", true),
            s(
                "method",
                "Repo.__init__",
                "def __init__(self, store: Store, limit: int = 3)",
                true
            ),
            s("field", "Repo.store", "self.store = store", true),
            s("field", "Repo.limit", "self.limit = limit", true),
            s("field", "Repo._items", "self._items: list[str] = []", false),
            s(
                "method",
                "Repo.size",
                "@property def size(self) -> int",
                true
            ),
            s(
                "method",
                "Repo.fetch",
                "async def fetch(self, id: int) -> \"Item | None\"",
                true
            ),
            s("method", "Repo._private", "def _private(self)", false),
            s("fn", "helper", "def helper(x, *args, **kwargs)", true),
            s("fn", "typed_only", "def typed_only() -> None", true),
        ]
    );
    // The attribute's type comes from the typed `__init__` parameter.
    let types: Vec<(String, String)> = parse(src)
        .member_types
        .into_iter()
        .map(|m| (m.member, m.type_name))
        .collect();
    assert_eq!(types, vec![("Repo.store".to_string(), "Store".to_string())]);
}

#[test]
fn dunder_all_decides_exports() {
    let src = "__all__ = ['public']\ndef public(): ...\ndef other(): ...\n";
    let exported: Vec<(String, bool)> = parse(src)
        .symbols
        .into_iter()
        .map(|s| (s.name, s.exported))
        .collect();
    assert_eq!(
        exported,
        vec![("public".into(), true), ("other".into(), false)]
    );
}

#[test]
fn imports_in_module_path_form() {
    let src = r#"
import os
import a.b.c
import numpy as np
from . import sibling
from .models import User, Item as It
from ..core.db import *
from pkg.sub import thing
try:
    import ujson as json
except ImportError:
    import json
"#;
    let imports: Vec<(String, Vec<(String, String)>)> = parse(src)
        .imports
        .into_iter()
        .map(|i| {
            (
                i.source,
                i.names.into_iter().map(|n| (n.imported, n.local)).collect(),
            )
        })
        .collect();
    let n = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(
        imports,
        vec![
            ("os".into(), vec![n("*", "os")]),
            ("a::b::c".into(), vec![n("*", "a.b.c")]),
            ("numpy".into(), vec![n("*", "np")]),
            (".".into(), vec![n("sibling", "sibling")]),
            (".::models".into(), vec![n("User", "User"), n("Item", "It")]),
            ("..::core::db".into(), vec![n("*", "*")]),
            ("pkg::sub".into(), vec![n("thing", "thing")]),
            ("ujson".into(), vec![n("*", "json")]),
            ("json".into(), vec![n("*", "json")]),
        ]
    );
    // `__init__.py` re-exports what it imports.
    let init = parse_at("pkg/__init__.py", "from .models import User\n");
    assert_eq!(init.imports.len(), 2);
    assert!(init.imports[1].reexport && !init.imports[0].reexport);
}

#[test]
fn call_forms() {
    let src = r#"
import pkg.mod
from . import util
from .svc import Service

registry = Registry.get_instance()

def top(svc: Service, other):
    helper()
    util.go()
    pkg.mod.run()
    svc.handle()
    repo = Repo()
    repo.save()
    other.thing()
    registry.add()
    made = Factory.create()
    made.build()

class Child(Parent):
    @login_required
    def m(self):
        self.other()
        self.store.get()
        super().m()
"#;
    let calls: Vec<(Option<String>, String)> = parse(src)
        .calls
        .into_iter()
        .map(|c| (c.caller, c.callee))
        .collect();
    let c = |caller: Option<&str>, callee: &str| (caller.map(String::from), callee.to_string());
    assert_eq!(
        calls,
        vec![
            c(None, "Registry.get_instance"),
            c(Some("top"), "helper"),
            c(Some("top"), "util::go"),
            c(Some("top"), "pkg::mod::run"),
            c(Some("top"), "Service::handle"),
            c(Some("top"), "Repo"),
            c(Some("top"), "Repo::save"),
            c(Some("top"), "other.thing"),
            c(Some("top"), "Registry::add"),
            c(Some("top"), "Factory.create"),
            c(Some("top"), "Factory::build"),
            c(Some("Child"), "login_required"),
            c(Some("Child.m"), "this.other"),
            c(Some("Child.m"), "this.store.get"),
            c(Some("Child.m"), "Parent::m"),
        ]
    );
}

fn write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn project(files: &[(&str, &str)]) -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    for (path, contents) in files {
        write(&tmp.path().join(path), contents);
    }
    caldec::index::run(&p).unwrap();
    (tmp, p)
}

fn edges(p: &Project) -> Vec<(&'static str, String, String)> {
    graph::load(p)
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|e| (e.kind.code(), e.from, e.to))
        .collect()
}

fn has(p: &Project, kind: &'static str, from: &str, to: &str) -> bool {
    edges(p).contains(&(kind, from.to_string(), to.to_string()))
}

/// A FastAPI-style backend under `backend/` (not the project root), with a
/// package, a namespace package, re-exports and a script.
fn app_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("backend/app/__init__.py", ""),
        (
            "backend/app/models/__init__.py",
            "from .user import User\nfrom .base import Base\n",
        ),
        (
            "backend/app/models/base.py",
            "class Base:\n    def save(self):\n        pass\n",
        ),
        (
            "backend/app/models/user.py",
            "from .base import Base\n\nclass User(Base):\n    def rename(self, name: str) -> None:\n        self.save()\n",
        ),
        (
            "backend/app/services/users.py",
            r#"from app.models import User
from app.db import Session
from ..audit import log_event

class UserService:
    def __init__(self, db: Session):
        self.db = db

    def create(self) -> User:
        user = User()
        user.save()
        self.db.commit()
        log_event("created")
        return user

service = UserService.build()
"#,
        ),
        (
            "backend/app/db.py",
            "class Session:\n    def commit(self):\n        pass\n",
        ),
        ("backend/app/audit.py", "def log_event(name):\n    pass\n"),
        // A namespace package: no `__init__.py`.
        (
            "backend/app/routers/users.py",
            r#"from app.services import users
from app.services.users import service
import app.audit

def create_user():
    users.UserService.create(None)
    service.create()
    app.audit.log_event("route")
"#,
        ),
        (
            "backend/tests/test_users.py",
            "from app.models.user import User\n\ndef test_rename():\n    User().rename('x')\n",
        ),
        (
            "scripts/run.py",
            "import os\nfrom helper import go\n\ngo()\n\ndef later():\n    from helper import stop\n    stop()\n",
        ),
        (
            "scripts/helper.py",
            "def go():\n    pass\n\ndef stop():\n    pass\n",
        ),
    ]
}

#[test]
fn imports_resolve_from_the_file_layout() {
    let (_tmp, p) = project(&app_files());
    let import = |from: &str, to: &str| has(&p, "import", from, to);
    // Through the package's `__init__.py`; the re-exported name lands on its
    // definition.
    assert!(
        import(
            "backend/app/services/users.py",
            "backend/app/models/__init__.py"
        ),
        "{:#?}",
        edges(&p)
    );
    assert!(has(
        &p,
        "ref",
        "backend/app/services/users.py",
        "backend/app/models/user.py#User"
    ));
    // Relative, two levels up.
    assert!(import(
        "backend/app/services/users.py",
        "backend/app/audit.py"
    ));
    // `from pkg import module` (a namespace package) binds the module.
    assert!(import(
        "backend/app/routers/users.py",
        "backend/app/services/users.py"
    ));
    // Tests import the app by its top package name.
    assert!(import(
        "backend/tests/test_users.py",
        "backend/app/models/user.py"
    ));
    // A script's sibling module; the standard library is external.
    assert!(import("scripts/run.py", "scripts/helper.py"));
    assert!(import("scripts/run.py", "pkg:os"));
}

#[test]
fn calls_resolve_through_modules_types_and_inheritance() {
    let (_tmp, p) = project(&app_files());
    let call = |from: &str, to: &str| has(&p, "call", from, to);
    let create = "backend/app/services/users.py#UserService.create";
    // A class instantiation, then an inherited method on the instance.
    assert!(
        call(create, "backend/app/models/user.py#User"),
        "{:#?}",
        edges(&p)
    );
    assert!(call(create, "backend/app/models/base.py#Base.save"));
    // `self.db.commit()` through the typed `__init__` parameter.
    assert!(call(create, "backend/app/db.py#Session.commit"));
    assert!(call(create, "backend/app/audit.py#log_event"));
    // `self.save()` inherited from the base class.
    assert!(call(
        "backend/app/models/user.py#User.rename",
        "backend/app/models/base.py#Base.save"
    ));
    let route = "backend/app/routers/users.py#create_user";
    // `module.Class.method()`, a typed global imported from another module,
    // and a dotted module path from `import app.audit`.
    assert!(call(
        route,
        "backend/app/services/users.py#UserService.create"
    ));
    assert!(call(route, "backend/app/audit.py#log_event"));
    // Module-level code in a script.
    assert!(call("scripts/run.py", "scripts/helper.py#go"));
    // An import inside the function that uses it.
    assert!(call("scripts/run.py#later", "scripts/helper.py#stop"));
    assert!(call(
        "backend/tests/test_users.py#test_rename",
        "backend/app/models/user.py#User.rename"
    ));
}

#[test]
fn views_show_python_signatures() {
    let (_tmp, p) = project(&app_files());
    let ix = Index::load(&p).unwrap();
    let out = query::run(
        &p,
        &ix,
        &Target::File("backend/app/services/users.py".into()),
        Opts::default(),
    )
    .unwrap();
    assert!(out.contains("class UserService"), "{out}");
    assert!(out.contains("def create(self) -> User"), "{out}");
    assert!(!out.contains("export"), "{out}");
    let sym = query::run(
        &p,
        &ix,
        &Target::Symbol("Base.save".into()),
        Opts::default(),
    )
    .unwrap();
    assert!(sym.contains("UserService.create"), "{sym}");
}
