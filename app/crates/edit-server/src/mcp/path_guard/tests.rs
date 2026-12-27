use super::*;
use std::fs;

/// A made-up computer: a person's home with their files, Edit's data in it, and one project's folders.
struct Place {
    _dir: tempfile::TempDir,
    root: PathBuf,
    known: Known,
}

impl Place {
    fn new() -> Self {
        // Not a hidden folder, as tempdir's own name is.
        let dir = tempfile::Builder::new().prefix("place").tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home/sam");
        let edit = home.join("editdata");
        for folder in [
            "Clips/My shots",
            "Clips/.secret",
            ".ssh",
            "editdata/media/p1/effects/title",
            "editdata/media/p2",
            "editdata/cache/tool-pictures/p1",
            "editdata/cache/tool-pictures/p2",
            "editdata/exports",
            "Movies/Edit",
        ] {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        for file in [
            "Clips/a.mp4",
            "Clips/b.mp4",
            "Clips/My shots/it's here.mov",
            "Clips/.secret/c.mp4",
            ".ssh/key.png",
            "notes.txt",
            "editdata/token.txt",
            "editdata/media/p1/own.mp4",
            "editdata/media/p2/theirs.mp4",
            "editdata/cache/tool-pictures/p1/1.jpg",
            "editdata/cache/tool-pictures/p2/2.jpg",
            "linked.mp4",
            "Movies/Edit/mine.mp4",
            "Movies/Edit/other.mp4",
        ] {
            fs::write(home.join(file), b"made up").unwrap();
        }
        let known = Known {
            tilde: home.clone(),
            person: Some(home.clone()),
            edits: vec![edit.clone()],
            media: vec![home.join("linked.mp4")],
            workshop: Some(edit.join("media/p1/effects")),
            folders: vec![edit.join("media/p1"), edit.join("cache/tool-pictures/p1")],
            exports: vec![home.join("Movies/Edit/mine.mp4")],
            export_folders: vec![home.join("Movies/Edit"), edit.join("exports")],
            said: Vec::new(),
            others: Vec::new(),
        };
        Self {
            _dir: dir,
            root,
            known,
        }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home/sam")
    }

    fn at(&self, path: &str) -> String {
        self.home().join(path).to_string_lossy().into_owned()
    }

    fn says(&mut self, line: &str) {
        self.known.said = vec![line.replace("HOME", &self.home().to_string_lossy())];
    }

    fn reads(&self, path: &str) -> bool {
        self.known.read(&self.at(path)).is_ok()
    }
}

#[test]
fn the_projects_own_files_open_and_nothing_else() {
    let place = Place::new();
    for path in [
        "editdata/media/p1/own.mp4",
        "editdata/cache/tool-pictures/p1/1.jpg",
        "linked.mp4",
        "Movies/Edit/mine.mp4",
    ] {
        assert!(place.reads(path), "{path}");
    }
    for path in [
        "Clips/a.mp4",
        "notes.txt",
        ".ssh/key.png",
        "editdata/token.txt",
        "editdata/media/p2/theirs.mp4",
        "editdata/cache/tool-pictures/p2/2.jpg",
        "editdata/media/p1/../p2/theirs.mp4",
        "Movies/Edit/other.mp4",
    ] {
        let why = place.known.read(&place.at(path)).unwrap_err();
        assert!(why.contains("drop the file into the chat"), "{path}: {why}");
    }
    assert!(place.known.read("linked.mp4").is_err());
}

#[test]
fn a_missing_file_is_only_said_missing_where_the_agent_may_look() {
    let place = Place::new();
    let own = place
        .known
        .read(&place.at("editdata/media/p1/gone.mp4"))
        .unwrap_err();
    assert!(own.starts_with("no file at"), "{own}");
    let there = place.known.read(&place.at("notes.txt")).unwrap_err();
    let not = place.known.read(&place.at("nothing.txt")).unwrap_err();
    assert_eq!(
        there.replace("notes.txt", ""),
        not.replace("nothing.txt", "")
    );
}

#[test]
fn a_path_the_person_typed_opens_however_it_was_written() {
    let mut place = Place::new();
    let quoted = "Clips/My shots/it's here.mov";
    for line in [
        "use HOME/Clips/My shots/it's here.mov at the start, please",
        "\"HOME/Clips/My shots/it's here.mov\"",
        "“HOME/Clips/My shots/it's here.mov”.",
        "'HOME/Clips/My shots/it's here.mov'",
        "`~/Clips/My shots/it's here.mov`",
        "~/Clips/My\\ shots/it\\'s\\ here.mov",
        "(see ~/Clips/My shots/it's here.mov)",
        "first ~/Clips/a.mp4 then ~/Clips/My shots/it's here.mov!",
        "everything in ~/Clips",
        "everything in ~/Clips/, and the rest",
        "the folder ~/Clips/My shots and ~/Clips/a.mp4",
    ] {
        place.says(line);
        assert!(place.reads(quoted), "{line}");
    }
    place.says("use ~/Clips/a.mp4");
    assert!(place.reads("Clips/a.mp4"));
    assert!(place.known.read("~/Clips/a.mp4").is_ok());
    assert!(!place.reads("Clips/b.mp4"));
    // A name that isn't there gives nothing beside it, its folder's start included.
    fs::create_dir_all(place.home().join("Clips/My")).unwrap();
    fs::write(place.home().join("Clips/My/x.mp4"), b"made up").unwrap();
    place.says("use ~/Clips/My other shots/z.mp4");
    assert!(!place.reads("Clips/My/x.mp4"));
}

#[test]
fn nothing_typed_opens_the_disk_the_home_hidden_folders_or_edits_data() {
    let mut place = Place::new();
    for line in [
        "/",
        "look in / for it",
        "~/",
        "HOME",
        "HOME/..",
        "HOME/Clips/..",
        "~/.ssh",
        "~/.ssh/key.png",
        "~/Clips",
        "~/editdata",
        "~/editdata/token.txt",
        "~/editdata/media/p2/theirs.mp4",
    ] {
        place.says(line);
        for path in [
            ".ssh/key.png",
            "Clips/.secret/c.mp4",
            "editdata/token.txt",
            "editdata/media/p2/theirs.mp4",
            "notes.txt",
        ] {
            assert!(!place.reads(path), "{line} opened {path}");
        }
    }
    // Edit's data in a folder they gave stays shut.
    place.known.person = Some(place.root.join("elsewhere"));
    place.says("HOME");
    assert!(place.reads("notes.txt"));
    assert!(!place.reads("editdata/token.txt"));
}

#[cfg(unix)]
#[test]
fn a_link_opens_only_what_it_leads_to() {
    use std::os::unix::fs::symlink;
    let mut place = Place::new();
    let effects = place.home().join("editdata/media/p1/effects/title");
    symlink(place.home().join(".ssh"), effects.join("out")).unwrap();
    symlink(place.home().join("notes.txt"), effects.join("notes.txt")).unwrap();
    symlink(effects.join("round"), effects.join("round")).unwrap();
    let inside = "editdata/media/p1/effects/title";
    assert!(!place.reads(&format!("{inside}/out/key.png")));
    assert!(!place.reads(&format!("{inside}/notes.txt")));
    assert!(!place.reads(&format!("{inside}/round")));
    // Media the project names there opens as the file it was, not as a link put in its place.
    let swapped = effects.join("still.png");
    symlink(place.home().join(".ssh/key.png"), &swapped).unwrap();
    place.known.media.push(swapped);
    assert!(!place.reads(&format!("{inside}/still.png")));
    // A link in a folder they gave leads no further than they gave.
    symlink(
        place.home().join("notes.txt"),
        place.home().join("Clips/notes"),
    )
    .unwrap();
    place.says("~/Clips");
    assert!(!place.reads("Clips/notes"));
    // Their own link to a folder does, and what's returned is the real file.
    symlink(place.home().join("Clips"), place.home().join("Shots")).unwrap();
    place.says("~/Shots");
    assert_eq!(
        place.known.read("~/Shots/a.mp4").unwrap(),
        place.home().join("Clips/a.mp4")
    );
}

#[test]
fn another_projects_media_opens_once_its_been_named() {
    let mut place = Place::new();
    assert!(!place.reads("editdata/media/p2/theirs.mp4"));
    place.known.others = vec![place.home().join("editdata/media/p2/theirs.mp4")];
    assert!(place.reads("editdata/media/p2/theirs.mp4"));
    assert!(!place.reads("editdata/media/p2/else.mp4"));
}

#[test]
fn an_export_goes_only_over_this_projects_own() {
    let place = Place::new();
    let write = |path: &str| place.known.write(&place.at(path));
    assert!(write("Movies/Edit/new.mp4").is_ok());
    assert!(write("Movies/Edit/Channel/new.mp4").is_ok());
    assert!(write("Movies/Edit/mine.mp4").is_ok());
    assert!(write("editdata/exports/new.mp4").is_ok());
    assert!(write("Movies/Edit/other.mp4")
        .unwrap_err()
        .contains("give another name"));
    for path in [
        "Movies/new.mp4",
        "Movies/Edit/../new.mp4",
        "editdata/token.txt",
    ] {
        assert!(write(path).unwrap_err().contains("exports go in"), "{path}");
    }
}

#[cfg(unix)]
#[test]
fn an_export_never_goes_through_a_link() {
    use std::os::unix::fs::symlink;
    let place = Place::new();
    let folder = place.home().join("Movies/Edit");
    symlink(place.home().join("Clips"), folder.join("out")).unwrap();
    symlink(place.home().join("notes.txt"), folder.join("link.mp4")).unwrap();
    symlink(place.home().join("gone.txt"), folder.join("dangling.mp4")).unwrap();
    for path in ["out/new.mp4", "link.mp4", "dangling.mp4"] {
        assert!(
            place
                .known
                .write(&place.at(&format!("Movies/Edit/{path}")))
                .is_err(),
            "{path}"
        );
    }
}

#[test]
fn a_very_long_line_is_looked_through_in_bounds() {
    let mut place = Place::new();
    place.says(&format!("~/Clips/a.mp4 {}", "and so on ".repeat(20_000)));
    assert!(place.reads("Clips/a.mp4"));
}

#[test]
fn readings_end_where_a_name_would_be_too_long() {
    let long = "n".repeat(NAME_MOST);
    for rest in [
        "/a/b.mp4".to_owned(),
        format!("/{long}"),
        format!("/{long} more words"),
        format!("/a/{long}/b c"),
        format!("/a b/{long}x/c d/e"),
        format!("/a/{long} ....,,,, and on"),
        format!("/{}", "word ".repeat(200)),
    ] {
        let furthest = furthest_end(&rest);
        for end in 0..=rest.len() {
            let text = rest.get(..end).unwrap();
            let refused = text.split('/').any(|name| name.len() > NAME_MOST);
            assert_eq!(refused, end > furthest, "{rest} cut at {end}");
        }
    }
}
