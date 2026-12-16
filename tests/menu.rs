mod common;

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use common::Project;
use dawnbundle::{BundleEditor, DawnBundleParser};

fn menu(project: &Project, path: &str, script: &str) -> String {
    let mut process = Command::new(env!("CARGO_BIN_EXE_dawnbundle"))
        .current_dir(&project.0)
        .args(["read", &format!("--file-path={path}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let result = process.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn only_the_menu_limits_hex_to_sixteen_rows() {
    let p = Project::new();
    let bytes: Vec<_> = (0..=255).chain([0xaa, 0xbb]).collect();
    p.write("resources/long", &bytes);
    p.write("resources/exact", &bytes[..256]);
    p.write("resources/tiny", [0xff]);
    p.write("resources/empty", []);
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    let original = p.read("base.dbundle");
    for (name, count, truncated) in [
        ("long", 16, true),
        ("exact", 16, false),
        ("tiny", 1, false),
        ("empty", 0, false),
    ] {
        let text = menu(&p, "base.dbundle", &format!("view {name}\nq\n"));
        assert!(text.contains("View HEX"));
        assert!(text.contains("HEX   "));
        let rows: Vec<_> = text.lines().filter(|s| s.starts_with("000000")).collect();
        assert_eq!(rows.len(), count);
        assert_eq!(text.lines().any(|s| s == "..."), truncated);
        if count == 16 {
            assert!(rows[0].starts_with("00000000  00 01 02 03"));
            assert!(rows[15].starts_with("000000F0  F0 F1 F2 F3"));
        }
    }
    assert_eq!(p.read("base.dbundle"), original);
    assert!(!p.0.join("base.dbundle.bak").exists());
    assert_eq!(
        p.ok(&["read", "--file-path=base.dbundle", "--resource=long"]),
        bytes
    );
    assert_eq!(p.ok(&["get", "base.dbundle", "long"]), bytes);
    let bundle = DawnBundleParser::open(p.0.join("base.dbundle")).unwrap();
    assert_eq!(bundle.read_file("long").unwrap(), bytes);
    assert!(
        p.error(&[
            "read",
            "--file-path=base.dbundle",
            "--stream",
            "--resource=long"
        ])
        .contains("cannot be combined")
    );
}

#[test]
fn edits_are_visible_before_save_but_quit_and_eof_do_not_write() {
    let p = Project::new();
    p.write("resources/old", "before");
    p.write("local file", "after");
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    let original = p.read("base.dbundle");
    let output = menu(
        &p,
        "base.dbundle",
        "replace 1 local file\n1\ndiscard\nview old\ndelete old\nquit\n",
    );
    assert!(output.contains("|after|"));
    assert!(output.contains("|before|"));
    assert!(output.contains("(no resources)"));
    assert!(output.contains("Unsaved changes discarded"));
    menu(&p, "base.dbundle", "delete old\n");
    assert_eq!(p.read("base.dbundle"), original);
    assert!(!p.0.join("base.dbundle.bak").exists());
}

#[test]
fn save_backs_up_each_revision_and_preserves_other_bytes() {
    let p = Project::new();
    p.write("resources/old", "before");
    p.write("resources/keep", [255, 10, 0]);
    p.write("resources/gone", "remove");
    p.write("local file", "after");
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    let original = p.read("base.dbundle");
    let text = menu(
        &p,
        "base.dbundle",
        concat!(
            "add old local file\nadd ../invalid local file\n",
            "add\nnew folder/file\nlocal file\nreplace old local file\n",
            "delete gone\nsave\nview new folder/file\ndelete old\nsave\nq\n"
        ),
    );
    assert!(text.contains("already exists"));
    assert!(text.contains("invalid resource path"));
    assert!(text.contains("|after|"));
    assert_eq!(p.read("base.dbundle.bak"), original);
    let prev = DawnBundleParser::open(p.0.join("base.dbundle.bak.1")).unwrap();
    assert_eq!(prev.read_file("old").unwrap(), b"after");
    let current = DawnBundleParser::open(p.0.join("base.dbundle")).unwrap();
    assert_eq!(current.read_file("new folder/file").unwrap(), b"after");
    assert_eq!(current.read_file("keep").unwrap(), [255, 10, 0]);
    assert!(current.read_file("old").is_err() && current.read_file("gone").is_err());
    p.ok(&["check", "--file-path=base.dbundle"]);
}

#[test]
fn saving_a_diff_only_updates_the_diff_and_keeps_deletion_records() {
    let p = Project::new();
    p.write("resources/inherited", "same");
    p.write("resources/modify", "old");
    p.write("resources/remove", "old");
    p.write("resources/removed-before", "old");
    p.write("update/inherited", "same");
    p.write("update/modify", "old");
    p.write("update/remove", "old");
    p.write("update/new", "new");
    p.write("replacement", "replacement");
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    p.ok(&[
        "create",
        "diff",
        "--dir=update",
        "--base-path=base.dbundle",
        "--output=patch",
        "--full",
    ]);
    let original = p.read("base.dbundle");
    let diff = p.read("patch.dbundle");
    let text = menu(
        &p,
        "patch.dbundle",
        "view inherited\nreplace modify replacement\ndelete remove\ndelete new\nadd extra replacement\nsave\nquit\n",
    );
    assert!(text.contains("base     inherited") && text.contains("|same|"));
    assert_eq!(p.read("base.dbundle"), original);
    assert_eq!(p.read("patch.dbundle.bak"), diff);
    assert!(!p.0.join("base.dbundle.bak").exists());
    let edited = DawnBundleParser::open(p.0.join("patch.dbundle")).unwrap();
    assert_eq!(edited.read_file("inherited").unwrap(), b"same");
    assert_eq!(edited.read_file("modify").unwrap(), b"replacement");
    assert_eq!(edited.read_file("extra").unwrap(), b"replacement");
    for path in ["remove", "removed-before", "new"] {
        assert!(edited.read_file(path).is_err());
    }
    let listing = String::from_utf8(p.ok(&["check", "--file-path=patch.dbundle"])).unwrap();
    assert!(!listing.contains("inherited"));
    assert!(listing.contains("delete \"remove\""));
    assert!(!listing.contains("delete \"new\""));
}

#[test]
fn paging_and_renaming_an_inherited_resource_keeps_the_original_base() {
    let p = Project::new();
    for n in 1..=13 {
        p.write(&format!("resources/file-{n:02}"), format!("data {n}"));
    }
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    p.ok(&[
        "create",
        "diff",
        "--dir=update",
        "--base-path=base.dbundle",
        "--output=patch",
    ]);
    let text = menu(
        &p,
        "patch.dbundle",
        "next\n13\nrename 13 moved\nrename moved new name\nview new name\nsave\nq\n",
    );
    assert!(text.contains("Page 2/2"));
    assert_eq!(text.matches("|data 13|").count(), 2);
    let bundle = DawnBundleParser::open(p.0.join("patch.dbundle")).unwrap();
    assert!(bundle.read_file("file-13").is_err());
    assert_eq!(bundle.read_file("new name").unwrap(), b"data 13");
    assert_eq!(p.ok(&["get", "base.dbundle", "file-13"]), b"data 13");
}

#[test]
fn failed_save_preserves_the_current_file_and_cleans_up() {
    let p = Project::new();
    p.write("resources/one", "original");
    p.write("update/other", "other");
    p.write("source", "staged data");
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    p.ok(&["create", "base", "--dir=update", "--output=external"]);
    let path = p.0.join("base.dbundle");
    let mut editor = BundleEditor::open(&path, None).unwrap();
    let original = p.read("base.dbundle");
    editor.put("add", &p.0.join("source"), false).unwrap();
    p.write("source", "different");
    assert!(editor.save().is_err());
    assert_eq!(p.read("base.dbundle"), original);
    p.write("source", "staged data");
    let external = p.read("external.dbundle");
    fs::rename(&path, p.0.join("previous.dbundle")).unwrap();
    p.write("base.dbundle", &external);
    assert!(editor.save().is_err());
    assert!(editor.is_dirty());
    assert_eq!(p.read("base.dbundle"), external);
    assert!(!p.0.join("base.dbundle.bak").exists());
    assert!(!p.0.join("base.dbundle.tmp").exists());
}
