//! C#: types and members, namespaces mapped to directories, and calls
//! through declared types.

use caldec::graph;
use caldec::index;
use caldec::lang::adapter_for;
use caldec::project::Project;
use std::fs;
use tempfile::TempDir;

fn symbols(src: &str) -> Vec<(&'static str, String, bool)> {
    let parsed = adapter_for("A.cs").unwrap().parse("A.cs", src.as_bytes()).unwrap();
    assert!(parsed.error_lines.is_empty(), "syntax errors in {src}");
    parsed.symbols.into_iter().map(|s| (s.kind.code(), s.name, s.exported)).collect()
}

fn s(kind: &'static str, name: &str, exported: bool) -> (&'static str, String, bool) {
    (kind, name.to_string(), exported)
}

#[test]
fn types_and_members() {
    let src = "using System;\nnamespace Acme.Users;\npublic class Svc : Base {\n  private readonly IRepo _repo;\n  public const int Max = 3;\n  public int Count { get; set; }\n  public Svc(IRepo r) { _repo = r; }\n  public int Twice(int x) => x * 2;\n  public static void Util() {}\n  public enum Mode { Fast, Safe }\n  public record Pair(int A);\n}\npublic interface IRepo { User Find(string id); }\npublic delegate void Handler(int x);\npublic struct Point { public int X, Y; }";
    assert_eq!(
        symbols(src),
        vec![
            s("class", "Svc", true),
            s("field", "Svc._repo", false),
            s("field", "Svc.Max", true),
            s("field", "Svc.Count", false),
            s("method", "Svc.Svc", false),
            s("method", "Svc.Twice", false),
            s("method", "Svc.Util", true),
            s("enum", "Svc.Mode", false),
            s("field", "Svc.Mode.Fast", true),
            s("field", "Svc.Mode.Safe", true),
            s("class", "Svc.Pair", false),
            s("field", "Svc.Pair.A", false),
            s("iface", "IRepo", true),
            s("method", "IRepo.Find", false),
            s("type", "Handler", true),
            s("class", "Point", true),
            s("field", "Point.X", false),
            s("field", "Point.Y", false),
        ]
    );
}

fn project_with(files: &[(&str, &str)]) -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    for (path, contents) in files {
        let full = tmp.path().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, contents).unwrap();
    }
    (tmp, p)
}

fn has(p: &Project, kind: &str, from: &str, to: &str) -> bool {
    graph::load(p).unwrap().unwrap().iter().any(|e| e.kind.code() == kind && e.from == from && e.to == to)
}

#[test]
fn namespaces_and_calls_resolve() {
    let (_tmp, p) = project_with(&[
        // A project folder named for its root namespace.
        ("src/Acme.Core/Strings.cs", "namespace Acme.Core { public static class Strings { public static string Trim(string s) => s; } }"),
        // The root namespace left out of the path.
        ("src/Acme.App/Users/IRepo.cs", "namespace Acme.App.Users;\npublic interface IRepo { User Find(string id); void Save(User u); }"),
        ("src/Acme.App/Users/User.cs", "namespace Acme.App.Users;\npublic class User { public User Rename(string n) => this; }"),
        (
            "src/Acme.App/Users/Svc.cs",
            "using Acme.Core;\nusing System.Linq;\nnamespace Acme.App.Users;\npublic class Svc {\n  private readonly IRepo _repo;\n  public User Go(string id, string n) {\n    var u = _repo.Find(id);\n    var made = new User();\n    made.Rename(Strings.Trim(n));\n    this._repo.Save(u);\n    Helper();\n    return u;\n  }\n  void Helper() {}\n}",
        ),
        ("src/Acme.App/Web/Ctl.cs", "using Acme.App.Users;\nusing R = Acme.App.Users.IRepo;\nnamespace Acme.App.Web;\npublic class Ctl { Svc svc; R repo; void H() { svc.Go(\"a\", \"b\"); repo.Find(\"x\"); } }"),
    ]);
    index::run(&p).unwrap();
    let users = "src/Acme.App/Users";
    let svc = format!("{users}/Svc.cs#Svc.Go");
    assert!(has(&p, "call", &svc, &format!("{users}/IRepo.cs#IRepo.Find")));
    assert!(has(&p, "call", &svc, &format!("{users}/IRepo.cs#IRepo.Save")));
    assert!(has(&p, "call", &svc, &format!("{users}/User.cs#User")), "new User()");
    assert!(has(&p, "call", &svc, &format!("{users}/User.cs#User.Rename")), "var from new");
    assert!(has(&p, "call", &svc, "src/Acme.Core/Strings.cs#Strings.Trim"));
    assert!(has(&p, "call", &svc, &format!("{users}/Svc.cs#Svc.Helper")));
    let ctl = "src/Acme.App/Web/Ctl.cs#Ctl.H";
    assert!(has(&p, "call", ctl, &svc));
    assert!(has(&p, "call", ctl, &format!("{users}/IRepo.cs#IRepo.Find")), "through a using alias");
    assert!(has(&p, "import", "src/Acme.App/Web/Ctl.cs", &format!("{users}/Svc.cs")));
    assert!(!has(&p, "import", "src/Acme.App/Web/Ctl.cs", &format!("{users}/User.cs")), "unused namespace files get no edge");
}

#[test]
fn global_usings_and_dotted_project_folders() {
    // eShop's layout: root namespace `Shop` left out of the folder names,
    // and the project folder `Ordering.API` named with a dot.
    let (_tmp, p) = project_with(&[
        ("src/Ordering.API/Ordering.API.csproj", "<Project />"),
        ("src/Ordering.API/GlobalUsings.cs", "global using Shop.Ordering.Domain;\nglobal using System;"),
        ("src/Ordering.Domain/Order.cs", "namespace Shop.Ordering.Domain;\npublic class Order { public void Ship() {} }"),
        (
            "src/Ordering.API/Application/Commands/Handler.cs",
            "namespace Shop.Ordering.API.Application.Commands;\npublic class Handler { void Go(Order o) { o.Ship(); new Helper().Run(); } }",
        ),
        ("src/Ordering.API/Application/Commands/Helper.cs", "namespace Shop.Ordering.API.Application.Commands;\npublic class Helper { public void Run() {} }"),
    ]);
    index::run(&p).unwrap();
    let go = "src/Ordering.API/Application/Commands/Handler.cs#Handler.Go";
    assert!(has(&p, "call", go, "src/Ordering.Domain/Order.cs#Order.Ship"), "through a global using");
    assert!(has(&p, "call", go, "src/Ordering.API/Application/Commands/Helper.cs#Helper"), "new Helper()");
}

#[test]
fn async_as_a_parameter_name() {
    // EF Core's tests name a `bool async` parameter and pass it on; the
    // grammar alone reads `F(async, …)` as an async lambda and loses the file.
    let src = "namespace T;\npublic class Q {\n  public virtual Task One(bool async)\n    => Run(async, ss => ss.Set<Gear>().Where(g => g.Ok), assertEmpty: true);\n  public async Task Two() { await Run(true, x => x); }\n  Task Run(bool async, object q, bool assertEmpty = false) => null;\n}";
    assert_eq!(
        symbols(src),
        vec![
            s("class", "Q", true),
            s("method", "Q.One", false),
            s("method", "Q.Two", false),
            s("method", "Q.Run", false),
        ]
    );
    let parsed = adapter_for("A.cs").unwrap().parse("A.cs", src.as_bytes()).unwrap();
    let one = parsed.symbols.iter().find(|s| s.name == "Q.One").unwrap();
    assert!(one.signature.contains("bool async"), "signatures keep the source text: {}", one.signature);
}

#[test]
fn partial_classes_across_files() {
    // Newtonsoft's `JsonReader` is split into `JsonReader.cs` and
    // `JsonReader.Async.cs`; a call through the type finds the right part.
    let (_tmp, p) = project_with(&[
        ("Lib/JsonReader.Async.cs", "namespace Lib;\npublic abstract partial class JsonReader { public virtual Task<bool> ReadAsync() => null; }"),
        ("Lib/JsonReader.cs", "namespace Lib;\npublic abstract partial class JsonReader { public abstract bool Read(); }"),
        ("Tests/T.cs", "using Lib;\nnamespace Tests;\npublic class T { void Go(JsonReader r) { r.Read(); r.ReadAsync(); } }"),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "call", "Tests/T.cs#T.Go", "Lib/JsonReader.cs#JsonReader.Read"));
    assert!(has(&p, "call", "Tests/T.cs#T.Go", "Lib/JsonReader.Async.cs#JsonReader.ReadAsync"));
}
