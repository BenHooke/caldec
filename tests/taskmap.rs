//! `caldec query "<task>"`: one ranked map of the code a task touches.

use std::fs;
use std::path::Path;

use caldec::index;
use caldec::project::Project;
use caldec::query::Index;
use caldec::taskmap;
use tempfile::TempDir;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A small API: notes with an optional `title`, their routes and schemas,
/// and unrelated code that shares some of the task's plain words.
fn project() -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("app/models.py"),
        "from typing import Optional\n\n\nclass Note:\n    id: int\n    body: str\n    title: Optional[str] = None\n    summary: Optional[str] = None\n",
    );
    write(
        &d.join("app/schemas.py"),
        "from typing import Optional\n\n\nclass NoteRead:\n    id: int\n    body: str\n    title: Optional[str] = None\n\n\nclass NoteCreate:\n    body: str\n    title: Optional[str] = None\n",
    );
    write(
        &d.join("app/routers/notes.py"),
        "from app.models import Note\nfrom app.schemas import NoteCreate, NoteRead\n\nrouter = Router(prefix=\"/notes\")\n\n\ndef to_read(note: Note) -> NoteRead:\n    return NoteRead(id=note.id, body=note.body, title=note.title)\n\n\ndef create_note(payload: NoteCreate) -> NoteRead:\n    note = Note(body=payload.body, title=payload.title)\n    return to_read(note)\n\n\ndef list_notes() -> list:\n    return []\n",
    );
    write(
        &d.join("app/colors.py"),
        "def pick_color(name: str) -> str:\n    # optional colour for the list, up to 40 characters\n    return name[:40]\n",
    );
    index::run(&p).unwrap();
    (tmp, p)
}

#[test]
fn a_task_sentence_is_told_apart_from_names_and_words() {
    assert!(taskmap::is_task("Let notes have an optional color, up to 40 characters"));
    assert!(!taskmap::is_task("Note.title"));
    assert!(!taskmap::is_task("notes routers schemas"));
}

#[test]
fn the_map_ranks_the_code_the_task_is_about_with_line_ranges() {
    let (_tmp, p) = project();
    let ix = Index::load(&p).unwrap();
    let out = taskmap::run(
        &p,
        &ix,
        "Let notes record a colour: an optional `color`, up to 40 characters. Accept it when a note is created \
         with `POST /notes`, and return it with every note.",
    );
    assert!(out.starts_with("task map: "), "{out}");
    // The route's file is in the map, with its definitions' ranges.
    assert!(out.contains("== app/routers/notes.py\n"), "{out}");
    assert!(out.contains("11-13 def create_note(payload: NoteCreate) -> NoteRead"), "{out}");
    // A new field: where the fields like it are used, line by line.
    assert!(out.contains("the new field likely goes where fields like it are used"), "{out}");
    // ... with their text, ready to edit by number.
    assert!(
        out.contains("== app/routers/notes.py\n8 return NoteRead(id=note.id, body=note.body, title=note.title)\n12 note = Note(body=payload.body, title=payload.title)\n"),
        "{out}"
    );
    // Plain words the task shares with unrelated code don't pull it in first.
    let notes = out.find("app/routers/notes.py").unwrap();
    assert!(out.find("== app/colors.py").is_none_or(|c| c > notes), "{out}");
    assert!(out.len() <= taskmap::BUDGET + 200, "{} bytes", out.len());
}

#[test]
fn a_question_is_told_apart_from_a_change() {
    assert!(taskmap::is_question("Where is a note created, and what validates its title?"));
    assert!(taskmap::is_question("Trace how a note is saved: from the route to the database."));
    assert!(taskmap::is_question("Give a short overview of this repository: its main parts."));
    assert!(!taskmap::is_question("Let notes have an optional color, up to 40 characters."));
    assert!(!taskmap::is_question("Add a `?archived=true` filter to the note list."));
    assert!(!taskmap::is_question("Give notes a priority: low, normal or high. Explain nothing."));
}

#[test]
fn a_question_gets_a_small_map_without_edit_lines() {
    let (_tmp, p) = project();
    let ix = Index::load(&p).unwrap();
    let out = taskmap::run(&p, &ix, "Where is a note created, and which schema is returned for it?");
    assert!(out.starts_with("question map:"), "{out}");
    assert!(out.contains("app/routers/notes.py"), "{out}");
    assert!(!out.contains("new field"), "{out}");
    assert!(out.len() <= 3700, "{} bytes", out.len());
}
