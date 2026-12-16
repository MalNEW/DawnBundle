mod common;

use std::fs;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

use common::Project;
use dawnbundle::DawnBundleParser;

// Enough poorly compressible data to force repeated reads of the underlying file.
fn binary(seed: u64) -> Vec<u8> {
    let mut x = seed;
    (0..32_768)
        .flat_map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()
        })
        .collect()
}

#[test]
fn streams_have_independent_positions_and_share_the_open_file() {
    let p = Project::new();
    let a = binary(1);
    let b = binary(2);
    p.write("resources/a", &a);
    p.write("resources/empty", []);
    p.write("resources/素材/b", &b);
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    let path = p.0.join("base.dbundle");
    let bundle = DawnBundleParser::open(&path).unwrap();
    // Reads must work without reopening the original path.
    fs::rename(&path, p.0.join("moved.dbundle")).unwrap();
    let mut first = bundle.open_file("a").unwrap();
    let mut second = bundle.open_file("素材/b").unwrap();
    assert_eq!(first.len(), a.len() as u64);
    assert_eq!(first.read(&mut []).unwrap(), 0);
    assert!(bundle.open_file("empty").unwrap().is_empty());
    assert_eq!(bundle.read_file("empty").unwrap(), b"");
    assert!(bundle.open_file("missing").is_err());

    let mut buf = [0; 9_503];
    for (ab, bb) in a.chunks(buf.len()).zip(b.chunks(buf.len())) {
        first.read_exact(&mut buf[..ab.len()]).unwrap();
        assert_eq!(&buf[..ab.len()], ab);
        second.read_exact(&mut buf[..bb.len()]).unwrap();
        assert_eq!(&buf[..bb.len()], bb);
    }
    assert_eq!(first.read(&mut buf).unwrap(), 0);
    assert_eq!(second.read(&mut buf).unwrap(), 0);
    assert_eq!(bundle.read_file("a").unwrap(), a);
    let mut last = bundle.open_file("素材/b").unwrap();
    drop(bundle);
    let mut bytes = Vec::new();
    std::io::copy(&mut last, &mut bytes).unwrap();
    assert_eq!(bytes, b);
}

#[test]
fn diff_reader_resolves_overrides_inheritance_and_deletions() {
    let p = Project::new();
    p.write("resources/same", "base");
    p.write("resources/name", "old");
    p.write("resources/deleted", "obsolete");
    p.write("update/same", "base");
    p.write("update/name", "new");
    p.write("update/extra", []);
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    p.ok(&[
        "create",
        "diff",
        "--dir=update",
        "--base-path=base.dbundle",
        "--output=patch",
        "--full",
    ]);
    let path = p.0.join("patch.dbundle");
    let bundle = DawnBundleParser::open(&path).unwrap();
    assert_eq!(bundle.read_file("name").unwrap(), b"new");
    assert_eq!(bundle.read_file("same").unwrap(), b"base");
    assert!(bundle.read_file("extra").unwrap().is_empty());
    assert!(bundle.read_file("deleted").is_err());
    assert!(bundle.read_file("same {{base}}").is_err());

    let moved = p.0.join("elsewhere/base.dbundle");
    fs::create_dir(p.0.join("elsewhere")).unwrap();
    fs::rename(p.0.join("base.dbundle"), &moved).unwrap();
    let standalone = DawnBundleParser::open(&path).unwrap();
    assert_eq!(standalone.read_file("name").unwrap(), b"new");
    assert!(standalone.read_file("same").is_err());
    assert_eq!(bundle.read_file("same").unwrap(), b"base");
    let explicit = DawnBundleParser::open_with_base(&path, &moved).unwrap();
    assert_eq!(explicit.read_file("same").unwrap(), b"base");
    p.ok(&["create", "base", "--dir=update", "--output=wrong"]);
    assert!(DawnBundleParser::open_with_base(&path, p.0.join("wrong.dbundle")).is_err());
    assert_eq!(
        p.ok(&[
            "read",
            "--file-path=patch.dbundle",
            "--base-path=elsewhere/base.dbundle",
            "--resource=same"
        ]),
        b"base"
    );
    assert!(
        p.error(&["read", "--file-path=patch.dbundle", "--resource=deleted"])
            .contains("deleted")
    );
}

#[test]
fn cli_serves_each_request_before_the_next_one_arrives() {
    let p = Project::new();
    p.write("resources/base", "inherited");
    p.write("update/a = b", [0, 10, 255, 13]);
    p.write("update/empty", []);
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    p.ok(&[
        "create",
        "diff",
        "--dir=update",
        "--base-path=base.dbundle",
        "--output=patch",
    ]);
    assert_eq!(
        p.ok(&["read", "--file-path=patch.dbundle", "--resource=a = b"]),
        [0, 10, 255, 13]
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_dawnbundle"))
        .current_dir(&p.0)
        .args(["read", "--file-path=patch.dbundle", "--stream"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    for (name, expected) in [
        ("a = b", b"OK 4\n\0\n\xff\r".as_slice()),
        ("absent", b"ERR resource not found: absent\n"),
        ("empty", b"OK 0\n"),
        ("base", b"OK 9\ninherited"),
        ("a = b", b"OK 4\n\0\n\xff\r"),
    ] {
        writeln!(input, "{name}").unwrap();
        let mut bytes = vec![0; expected.len()];
        output.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, expected);
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    assert_eq!(output.read(&mut [0]).unwrap(), 0);
}

#[test]
fn a_bad_stream_does_not_break_other_resources_on_the_open_handle() {
    let p = Project::new();
    p.write("resources/a", binary(42));
    p.write("resources/b", "still valid");
    p.ok(&["create", "base", "--dir=resources", "--output=base"]);
    let bundle = DawnBundleParser::open(p.0.join("base.dbundle")).unwrap();
    let mut stream = bundle.open_file("a").unwrap();
    // Simulate a disk change after the bundle ID has already been verified.
    let mut bytes = p.read("base.dbundle");
    let start = u64::from_le_bytes(bytes[89..97].try_into().unwrap()) as usize + 32;
    bytes[start + 512] ^= 1;
    p.write("base.dbundle", bytes);
    assert!(std::io::copy(&mut stream, &mut std::io::sink()).is_err());
    assert!(bundle.read_file("a").is_err());
    assert_eq!(bundle.read_file("b").unwrap(), b"still valid");
}
