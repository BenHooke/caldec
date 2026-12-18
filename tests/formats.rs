//! The formats around code: SQL, stylesheets, templates, config and docs.
//! Their symbols, and how a query shows where they're used.

use caldec::lang::{Kind, adapter_for};
use caldec::query::{self, Index, Opts, Target};
use caldec::{index, project::Project};
use std::fs;

/// `(kind, name, first line, last line)` of each symbol `path` parses to.
fn symbols(path: &str, src: &str) -> Vec<(&'static str, String, usize, usize)> {
    let parsed = adapter_for(path).expect("an adapter").parse(path, src.as_bytes()).unwrap();
    parsed.symbols.into_iter().map(|s| (s.kind.code(), s.name, s.lines.0, s.lines.1)).collect()
}

fn names(path: &str, src: &str) -> Vec<String> {
    symbols(path, src).into_iter().map(|s| s.1).collect()
}

fn imports(path: &str, src: &str) -> Vec<String> {
    let parsed = adapter_for(path).unwrap().parse(path, src.as_bytes()).unwrap();
    parsed.imports.into_iter().map(|i| i.source).collect()
}

fn ask(files: &[(&str, &str)], target: Target, opts: Opts) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    for (f, text) in files {
        let path = tmp.path().join(f);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    query::run(&p, &ix, &target, opts).unwrap()
}

#[test]
fn sql_tables_columns_and_objects() {
    let src = "-- users; not a statement\n\
CREATE TABLE IF NOT EXISTS public.users (\n\
  id UUID PRIMARY KEY,\n\
  \"email\" TEXT NOT NULL, -- comment, with a comma\n\
  CONSTRAINT users_email UNIQUE (email),\n\
  PRIMARY KEY (id)\n\
);\n\
CREATE UNIQUE INDEX idx_users_email ON users (email);\n\
CREATE OR REPLACE VIEW active_users AS SELECT * FROM users WHERE note = 'a;b';\n\
CREATE TYPE mood AS ENUM ('sad', 'ok');\n\
CREATE FUNCTION touch() RETURNS trigger AS $$ BEGIN NEW.x = 1; RETURN NEW; END; $$ LANGUAGE plpgsql;\n\
ALTER TABLE users ADD COLUMN city TEXT, ADD COLUMN IF NOT EXISTS zip TEXT;\n\
ALTER TABLE users RENAME COLUMN city TO town;\n";
    let got = symbols("db/001_init.sql", src);
    let want: Vec<(&str, &str, usize)> = vec![
        ("class", "users", 2),
        ("field", "users.id", 3),
        ("field", "users.email", 4),
        ("var", "idx_users_email", 8),
        ("class", "active_users", 9),
        ("enum", "mood", 10),
        ("fn", "touch", 11),
        ("field", "users.city", 12),
        ("field", "users.zip", 12),
        ("field", "users.town", 13),
    ];
    let got: Vec<(&str, &str, usize)> = got.iter().map(|(k, n, l, _)| (*k, n.as_str(), *l)).collect();
    assert_eq!(got, want);
    assert_eq!(symbols("db/001_init.sql", src)[0].3, 7, "a table spans its statement");
}

#[test]
fn css_rules_variables_and_imports() {
    let src = ":root { --brand-color: #333; }\n\
.card, #main > .card-title:not(.wide) { color: red; }\n\
@media (min-width: 10px) { .card { margin: 0; } }\n\
@keyframes spin { from { opacity: 0; } }\n\
@import \"base.css\";\n";
    assert_eq!(names("static/site.css", src), ["brand-color", "card", "card-title", "card", "spin"]);
    assert_eq!(symbols("static/site.css", src)[1].0, Kind::Rule.code());
    assert_eq!(imports("static/site.css", src), ["base.css"]);
    assert!(names("static/site.min.css", src).is_empty(), "minified files are skipped");

    let scss = "@use 'theme';\n$gap: 4px;\n.nav {\n  &:hover { color: red; }\n  .item { padding: $gap; }\n}\n%button-base { color: red; }\n@mixin centered { margin: auto; }\n";
    assert_eq!(names("app/_nav.scss", scss), ["gap", "nav", "item", "button-base", "centered"]);
    assert_eq!(imports("app/_nav.scss", scss), ["theme"]);
}

#[test]
fn html_ids_forms_assets_and_template_blocks() {
    let src = "{% extends \"base.html\" %}\n\
{% block content %}\n\
<div id=\"checks-modal\" class=\"modal\">\n\
  <form name=\"login\" method=\"post\"></form>\n\
</div>\n\
<script src=\"/static/app.js\"></script>\n\
{% include 'parts/footer.html' %}\n\
{% endblock %}\n\
{% macro field(name) %}<input name=\"{{ name }}\">{% endmacro %}\n";
    let got: Vec<(&str, String, usize, usize)> = symbols("templates/page.html", src);
    let short: Vec<(&str, &str, usize, usize)> = got.iter().map(|(k, n, a, b)| (*k, n.as_str(), *a, *b)).collect();
    assert_eq!(
        short,
        [
            ("ns", "content", 2, 8),
            ("var", "checks-modal", 3, 5),
            ("var", "login", 4, 4),
            ("fn", "field", 9, 9),
        ]
    );
    assert_eq!(imports("templates/page.html", src), ["base.html", "/static/app.js", "parts/footer.html"]);
}

#[test]
fn config_keys_two_levels_deep() {
    let json = "{\n  \"name\": \"web\",\n  \"scripts\": {\n    \"build\": \"vite build\",\n    \"deep\": { \"x\": 1 }\n  }\n}\n";
    assert_eq!(names("package.json", json), ["name", "scripts", "scripts.build", "scripts.deep"]);
    assert!(names("package-lock.json", json).is_empty(), "lock files are skipped");

    let yaml = "name: CI\non:\n  push:\n    branches: [main]\njobs:\n  test:\n    runs-on: ubuntu\n";
    assert_eq!(names(".github/workflows/ci.yml", yaml), ["name", "on", "on.push", "jobs", "jobs.test"]);

    let toml = "title = \"x\"\n[server]\nport = 80\n[[bin]]\nname = \"a\"\n";
    let got = symbols("config.toml", toml);
    let short: Vec<(&str, &str)> = got.iter().map(|(k, n, _, _)| (*k, n.as_str())).collect();
    assert_eq!(short, [("var", "title"), ("ns", "server"), ("field", "server.port"), ("ns", "bin"), ("field", "bin.name")]);
}

#[test]
fn markdown_sections_and_links() {
    let src = "# Getting Started\nIntro, see [setup](docs/setup.md).\n\n## Install it\n```\n[not](a/link.md)\n```\nText.\n\n# API\n[site](https://x.dev) [here](#api)\n";
    let got = symbols("README.md", src);
    let short: Vec<(&str, usize, usize)> = got.iter().map(|(_, n, a, b)| (n.as_str(), *a, *b)).collect();
    assert_eq!(short, [("getting-started", 1, 9), ("install-it", 4, 9), ("api", 10, 11)]);
    assert_eq!(imports("README.md", src), ["docs/setup.md"]);
}

#[test]
fn formats_in_tool_directories_are_not_indexed() {
    assert!(adapter_for("backend/.sqlx/query-1.json").is_none());
    assert!(adapter_for(".next/cache/a.json").is_none());
    assert!(adapter_for(".claude/agents/worker.md").is_none());
    assert!(adapter_for(".github/workflows/ci.yml").is_some());
    assert!(adapter_for("src/.hidden/a.ts").is_some(), "code is indexed wherever it is");
}

#[test]
fn a_format_symbol_shows_the_files_that_mention_it() {
    let files = [
        ("db/001_init.sql", "CREATE TABLE chat_members (\n  chat_id UUID,\n  user_id UUID\n);\n"),
        ("src/db.rs", "pub fn members() -> &'static str {\n    \"SELECT user_id FROM chat_members\"\n}\n"),
        ("docs/schema.md", "# Schema\nThe chat_members table.\n"),
    ];
    let out = ask(&files, Target::Symbol("chat_members".into()), Opts::default());
    assert!(out.contains("mentioned in 1 other file: src/db.rs (1)"), "{out}");

    let out = ask(&files, Target::Symbol("chat_members.user_id".into()), Opts { sites: true, ..Opts::default() });
    assert!(out.contains("src/db.rs\n 2 text "), "{out}");
    assert!(!out.contains("schema.md"), "docs aren't sites: {out}");
}

#[test]
fn sites_of_a_css_class_cover_every_rule_and_use() {
    let files = [
        ("static/a.css", ".edit-name { color: red; }\n.row:hover .edit-name { color: blue; }\n"),
        ("templates/page.html", "<div class=\"edit-name\"></div>\n"),
        ("static/page.js", "$(\".edit-name\").click(go);\n"),
    ];
    let out = ask(&files, Target::Symbol("edit-name".into()), Opts { sites: true, ..Opts::default() });
    assert!(out.starts_with("edit-name is defined in 2 places, listed together:"), "{out}");
    for line in ["static/a.css\n 1 def", " 2 def", "static/page.js\n 1 text", "templates/page.html\n 1 text"] {
        assert!(out.contains(line), "{line:?} in {out}");
    }
}

#[test]
fn a_template_file_shows_the_code_that_names_it() {
    let files = [
        ("templates/front/channels.html", "{% block content %}x{% endblock %}\n"),
        ("templates/emails/channels.html", "{% block content %}y{% endblock %}\n"),
        ("app/views.py", "def channels(request):\n    return render(request, \"front/channels.html\")\n"),
    ];
    let out = ask(&files, Target::File("templates/front/channels.html".into()), Opts::default());
    assert!(out.contains("named in: app/views.py (1)"), "{out}");
    let out = ask(&files, Target::File("templates/emails/channels.html".into()), Opts::default());
    assert!(!out.contains("named in"), "{out}");
}

