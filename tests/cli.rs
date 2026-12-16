mod common;

use std::fs;
use std::process::Command;

use common::Project;
use sha2::{Digest, Sha256};

// Check the documented wire offsets independently of the internal parser.
fn check_v1(bytes: &[u8]) -> usize {
    assert_eq!(&bytes[..12], b"DawnBundle\x01\x00");
    let mut hash = Sha256::new();
    hash.update(&bytes[..57]);
    hash.update([0; 32]);
    hash.update(&bytes[89..]);
    assert_eq!(&hash.finalize()[..], &bytes[57..89]);
    let offset = u64::from_le_bytes(bytes[89..97].try_into().unwrap()) as usize;
    assert_eq!(&bytes[offset..offset + 6], b"7z\xbc\xaf\x27\x1c");
    offset
}

#[test]
fn base_has_a_stable_id_and_a_standalone_payload() {
    let p = Project::new();
    let data: Vec<u8> = (0..=255).cycle().take(250_000).collect();
    p.write("resources/素材/asset one", &data);
    p.write("resources/empty", []);
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    let bytes = p.read("base.dbundle");
    let offset = check_v1(&bytes);
    assert_eq!(
        &bytes[12..57],
        b"dawnbundle_base_file\0dawnbundle_base_file_id\0"
    );
    p.ok(&["payload", "base.dbundle", "base.7z"]);
    assert_eq!(p.read("base.7z"), bytes[offset..]);
    assert_eq!(p.ok(&["get", "base.dbundle", "素材/asset one"]), data);
    assert!(p.ok(&["get", "base.dbundle", "empty"]).is_empty());
    p.write("resources/素材/asset one", data);
    p.ok(&[
        "create",
        "base",
        "--dir=resources",
        "--output=again.dbundle",
    ]);
    assert_eq!(p.read("again.dbundle"), bytes);
    p.error(&["create", "base", "--dir=resources", "--output=base.dbundle"]);
    assert_eq!(p.read("base.dbundle"), bytes);
}

#[test]
fn partial_updates_override_changed_files_and_fall_back_to_the_exact_base() {
    let p = Project::new();
    p.write("resources/old", "unchanged");
    p.write("resources/also-here", "same");
    p.write("resources/sub/data", "before");
    p.write("update/sub/data", "after!");
    p.write("update/added", [0, 255]);
    p.write("update/also-here", "same");
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    let base = p.read("base.dbundle");
    p.ok(&[
        "create",
        "diff",
        "--base-path=base.dbundle",
        "--dir=update",
        "--output=patch",
    ]);
    let diff = p.read("patch.dbundle");
    check_v1(&diff);
    assert_eq!(
        &diff[12..57],
        b"dawnbundle_diff_file\0dawnbundle_diff_file_id\0"
    );
    assert_eq!(&diff[97..121], b"dawnbundle_base_file_id\0");
    assert_eq!(&diff[121..153], &base[57..89]);
    let listing =
        String::from_utf8(p.ok(&["inspect", "--file-path=patch.dbundle", "--verbose"])).unwrap();
    assert!(listing.contains("file 2 \"added\""));
    assert!(listing.contains("file 6 \"sub/data\""));
    assert!(listing.lines().any(|line| line == "old {{base}}"));
    assert!(listing.lines().any(|line| line == "also-here {{base}}"));
    assert!(!listing.contains("sub/data {{base}}"));
    assert!(!listing.contains("added {{base}}"));
    assert!(!listing.contains("delete "));
    assert_eq!(p.read("patch.dbundle"), diff);
    let checked = String::from_utf8(p.ok(&["check", "--file-path=patch.dbundle"])).unwrap();
    assert!(!checked.contains("{{base}}") && !checked.contains("also-here"));
    let get = |name| p.ok(&["get", "base.dbundle", "patch.dbundle", name]);
    assert_eq!(get("sub/data"), b"after!");
    assert_eq!(get("added"), [0, 255]);
    assert_eq!(get("old"), b"unchanged");
    assert_eq!(get("also-here"), b"same");
    assert!(
        p.error(&["get", "base.dbundle", "patch.dbundle", "old {{base}}"])
            .contains("not found")
    );
    assert_eq!(p.ok(&["get", "base.dbundle", "sub/data"]), b"before");
    assert_eq!(p.read("base.dbundle"), base);

    p.ok(&["create", "base", "--dir=update", "--output=wrong"]);
    assert!(
        p.error(&["get", "wrong.dbundle", "patch.dbundle", "added"])
            .contains("base ID")
    );
    assert_eq!(
        p.error(&[
            "create",
            "diff",
            "--base-path=patch.dbundle",
            "--dir=update",
            "--output=bad"
        ]),
        "generate difference bundle failed: dawnbundle_base_file not found"
    );
}

#[test]
fn full_snapshot_masks_deletions_and_no_op_updates_have_an_empty_archive() {
    let p = Project::new();
    p.write("resources/old", "version one");
    p.write("resources/keep", "retained");
    p.write("update/keep", "retained");
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    p.ok(&[
        "create",
        "diff",
        "--full",
        "--dir=update",
        "--base-path=base.dbundle",
        "--output=full",
    ]);
    let listing = String::from_utf8(p.ok(&["inspect", "--file-path=full.dbundle"])).unwrap();
    assert!(listing.contains("delete \"old\""));
    assert!(!listing.contains("old {{base}}"));
    assert!(listing.lines().any(|line| line == "keep {{base}}"));
    assert!(
        p.error(&["get", "base.dbundle", "full.dbundle", "old"])
            .contains("deleted")
    );
    assert_eq!(
        p.ok(&["get", "base.dbundle", "full.dbundle", "keep"]),
        b"retained"
    );
    assert_eq!(p.ok(&["get", "base.dbundle", "old"]), b"version one");

    p.ok(&[
        "create",
        "diff",
        "--base-path=base.dbundle",
        "--dir=resources",
        "--output=same",
    ]);
    p.ok(&["payload", "same.dbundle", "same.7z"]);
    let empty = p.read("same.7z");
    assert_eq!(empty.len(), 32);
    assert_eq!(empty[12..], [0; 20]);
    p.ok(&["payload", "full.dbundle", "full.7z"]);
    assert_eq!(p.read("full.7z"), empty);
}

#[test]
fn diff_checks_base_and_id_before_reading_the_update_or_creating_output() {
    let p = Project::new();
    let args = [
        "create",
        "diff",
        "--base-path=bad.dbundle",
        "--dir=missing-folder",
        "--output=patch",
    ];
    let missing = "generate difference bundle failed: dawnbundle_base_file not found";
    let invalid = "generate difference bundle failed: dawnbundle_base_file_id not found or invalid";
    assert_eq!(p.error(&args), missing);
    p.write("bad.dbundle", b"unrelated");
    assert_eq!(p.error(&args), missing);
    p.write("resources/data", "check this");
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    let base = p.read("base.dbundle");
    let offset = check_v1(&base);
    for len in [33, 57, 88, offset, base.len() - 1] {
        p.write("bad.dbundle", &base[..len]);
        assert_eq!(p.error(&args), invalid);
    }
    for index in [33, 57, 89, offset, offset + 32, base.len() - 1] {
        let mut bad = base.clone();
        bad[index] ^= 1;
        p.write("bad.dbundle", bad);
        assert_eq!(p.error(&args), invalid);
    }
    assert!(!p.0.join("patch.dbundle").exists());
}

#[test]
fn standard_7z_reader_extracts_payloads_when_bsdtar_is_available() {
    if let Err(error) = Command::new("bsdtar").arg("--version").output() {
        if error.kind() == std::io::ErrorKind::NotFound {
            eprintln!("skipping independent 7z check because bsdtar is unavailable");
            return;
        }
        panic!("{error}");
    }
    let p = Project::new();
    // Cross the 7z variable-length integer and empty-file bitmap boundaries.
    for i in 0..135 {
        let data = if i % 3 == 0 {
            Vec::new()
        } else {
            vec![i; 1024]
        };
        p.write(&format!("resources/sub/{i:03}"), &data);
    }
    p.write("update/sub/002", "changed");
    p.write("update/extra", []);
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    p.ok(&[
        "create",
        "diff",
        "--base-path=base.dbundle",
        "--dir=update",
        "--output=patch",
    ]);
    p.ok(&[
        "create",
        "diff",
        "--base-path=base.dbundle",
        "--dir=resources",
        "--output=empty",
    ]);
    for name in ["base", "patch", "empty"] {
        p.ok(&["check", &format!("--file-path={name}.dbundle")]);
        p.ok(&["payload", &format!("{name}.dbundle"), &format!("{name}.7z")]);
        fs::create_dir(p.0.join(name)).unwrap();
        let result = Command::new("bsdtar")
            .current_dir(&p.0)
            .args(["-xf", &format!("{name}.7z"), "-C", name])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    for i in 0..135 {
        assert_eq!(
            p.read(&format!("resources/sub/{i:03}")),
            p.read(&format!("base/sub/{i:03}"))
        );
    }
    assert_eq!(p.read("patch/sub/002"), b"changed");
    assert!(p.read("patch/extra").is_empty());
    assert!(!p.0.join("patch/sub/001").exists());
    assert_eq!(fs::read_dir(p.0.join("empty")).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn symlinks_are_rejected_without_writing_a_bundle() {
    let p = Project::new();
    p.write("outside", "private");
    std::os::unix::fs::symlink("../outside", p.0.join("resources/link")).unwrap();
    assert!(
        p.error(&["create", "base", "--dir=resources", "--output=output"])
            .contains("not a regular file")
    );
    assert!(!p.0.join("output.dbundle").exists());
}

#[test]
fn check_and_inspect_print_the_same_banner_and_detect_the_actual_format() {
    let p = Project::new();
    p.write("assets = 1/empty", []);
    p.write("assets = 1/素材/title.txt", "old");
    p.write("update/素材/title.txt", "new");
    p.ok(&[
        "create",
        "base",
        "--output=diff=1.dbundle",
        "--dir=assets = 1",
    ]);
    p.ok(&[
        "create",
        "diff",
        "--base-path=diff=1.dbundle",
        "--output=base",
        "--dir=update",
    ]);
    fs::rename(p.0.join("base.dbundle"), p.0.join("base.bin")).unwrap();

    for (command, path, kind, names) in [
        ("check", "diff=1.dbundle", "base", "empty\n素材/title.txt\n"),
        (
            "inspect",
            "diff=1.dbundle",
            "base",
            "empty\n素材/title.txt\n",
        ),
        ("check", "base.bin", "diff", "素材/title.txt\n"),
        (
            "inspect",
            "base.bin",
            "diff",
            "empty {{base}}\n素材/title.txt\n",
        ),
    ] {
        let expected = format!(
            "----\nDawnBundle Version: {} Bundle format: {kind}\n----\nBundle content:\n{names}",
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(
            p.ok(&[command, &format!("--file-path={path}")]),
            expected.as_bytes()
        );
    }
}

#[test]
fn named_options_are_required_and_unambiguous() {
    let p = Project::new();
    assert!(p.error(&["create", "base", "--output=x"]).contains("--dir"));
    assert!(
        p.error(&["create", "diff", "--base-path=base.dbundle", "--output=x"])
            .contains("--dir")
    );
    assert!(
        p.error(&["create", "diff", "--dir=update", "--output=x"])
            .contains("--base-path")
    );
    assert!(
        p.error(&["create", "base", "--dir=resources"])
            .contains("--output")
    );
    assert!(
        p.error(&[
            "create",
            "base",
            "--dir=resources",
            "--dir=update",
            "--output=x"
        ])
        .contains("duplicate")
    );
    assert!(
        p.error(&["create", "base", "--dir=resources", "--output=x", "--full"])
            .contains("--full")
    );
    for command in ["check", "inspect"] {
        assert!(p.error(&[command]).contains("--file-path"));
        assert!(p.error(&[command, "--file-path="]).contains("empty path"));
        assert!(
            p.error(&[command, "--file-path=x", "--dir=resources"])
                .contains("unknown option")
        );
    }
    assert!(!p.0.join("x.dbundle").exists());
}

#[test]
fn check_verifies_each_files_hash_even_with_a_valid_bundle_id() {
    let p = Project::new();
    p.write("resources/data", "unchanged data");
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    let mut bytes = p.read("base.dbundle");
    let payload = check_v1(&bytes);
    // The last field in this single-entry base index is the file SHA-256.
    bytes[payload - 1] ^= 1;
    p.write("corrupt.dbundle", &bytes);
    for command in ["check", "inspect"] {
        assert!(
            p.error(&[command, "--file-path=corrupt.dbundle"])
                .contains("bundle ID mismatch")
        );
    }
    bytes[57..89].fill(0);
    let id = Sha256::digest(&bytes);
    bytes[57..89].copy_from_slice(&id);
    p.write("corrupt.dbundle", bytes);
    assert!(
        p.error(&["check", "--file-path=corrupt.dbundle"])
            .contains("resource checksum mismatch")
    );
}

#[test]
fn inspect_finds_a_verified_base_beside_the_diff_or_at_an_explicit_path() {
    let p = Project::new();
    p.write("resources/music/theme.ogg", "inherited");
    p.write("update/title.txt", "new");
    fs::create_dir(p.0.join("updates")).unwrap();
    p.ok(&["create", "base", "--dir=resources", "--output=original"]);
    p.ok(&[
        "create",
        "diff",
        "--base-path=original.dbundle",
        "--dir=update",
        "--output=updates/patch",
    ]);
    let inspect = ["inspect", "--file-path=updates/patch.dbundle"];
    let explicit = p.ok(&[inspect[0], inspect[1], "--base-path=original.dbundle"]);
    assert!(explicit.ends_with(b"music/theme.ogg {{base}}\ntitle.txt\n"));

    // An unrelated base and a damaged copy claiming the correct ID are both ignored.
    p.write("other/wrong", "unrelated");
    p.ok(&["create", "base", "--dir=other", "--output=updates/other"]);
    let mut damaged = p.read("original.dbundle");
    let offset = check_v1(&damaged);
    damaged[offset + 32] ^= 1;
    p.write("updates/damaged.dbundle", damaged);
    let without_base = p.run(&inspect);
    assert!(without_base.status.success());
    assert!(
        without_base
            .stdout
            .ends_with(b"Bundle content:\ntitle.txt\n")
    );
    assert!(
        String::from_utf8(without_base.stderr)
            .unwrap()
            .contains("--base-path")
    );

    p.write("updates/renamed.dbundle", p.read("original.dbundle"));
    assert_eq!(p.ok(&inspect), explicit);
    // An explicit path takes precedence even when a valid sibling exists.
    let missing = p.run(&[inspect[0], inspect[1], "--base-path=missing.dbundle"]);
    assert!(missing.status.success());
    assert_eq!(missing.stdout, without_base.stdout);
    let warning = String::from_utf8(missing.stderr).unwrap();
    assert!(warning.contains("warning") && warning.contains("missing.dbundle"));
    assert!(
        p.error(&[inspect[0], inspect[1], "--base-path=updates/other.dbundle"])
            .contains("base ID")
    );
    assert!(
        p.error(&[
            inspect[0],
            inspect[1],
            "--base-path=updates/damaged.dbundle"
        ])
        .contains("bundle ID mismatch")
    );
    assert!(
        p.error(&[
            "inspect",
            "--file-path=original.dbundle",
            "--base-path=original.dbundle"
        ])
        .contains("only valid")
    );
}
