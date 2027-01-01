//! Extraction must not write outside the destination directory — ever.
//!
//! The obvious attack is a `../../` in the entry name, which
//! `rejects_zip_slip` in roundtrip.rs covers. These tests cover the subtler
//! one: a name with no `..` in it at all that still escapes, because something
//! along its path is a *symlink*. tar is the format that makes this reachable
//! from an archive alone, since it is the only one of ours that stores links.

use std::fs;
use std::path::{Path, PathBuf};
use ziplark_core::*;

/// A scratch area holding a `dest` we extract into and an `outside` directory
/// that nothing we do may ever touch.
struct Sandbox {
    root: PathBuf,
    dest: PathBuf,
    outside: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("ziplark-safety-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dest = root.join("dest");
        let outside = root.join("outside");
        fs::create_dir_all(&dest).unwrap();
        fs::create_dir_all(&outside).unwrap();
        Self {
            root,
            dest,
            outside,
        }
    }

    fn archive(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// The whole point of every test in this file.
    fn assert_nothing_escaped(&self) {
        let leaked: Vec<_> = fs::read_dir(&self.outside)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            leaked.is_empty(),
            "extraction wrote outside the destination: {leaked:?}"
        );
    }
}

fn extract_into(archive: &Path, dest: &Path) -> Result<ExtractReport> {
    let mut opts = ExtractOptions::new(dest);
    opts.overwrite = true;
    extract(archive, &opts, None)
}

/// Build a tar from (entry, optional link target) pairs.
fn write_tar(path: &Path, build: impl FnOnce(&mut tar::Builder<fs::File>)) {
    let mut builder = tar::Builder::new(fs::File::create(path).unwrap());
    build(&mut builder);
    builder.finish().unwrap();
}

fn link_entry(kind: tar::EntryType, name: &str, target: &str) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(kind);
    h.set_size(0);
    h.set_mode(0o777);
    h.set_path(name).unwrap();
    h.set_link_name(target).unwrap();
    h.set_cksum();
    h
}

fn file_entry(name: &str, len: u64) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Regular);
    h.set_size(len);
    h.set_mode(0o644);
    h.set_path(name).unwrap();
    h.set_cksum();
    h
}

/// The reported vulnerability: `evil -> /somewhere/else`, then `evil/owned.txt`.
/// Neither name contains `..`, so a name-only guard passes both, and the second
/// write lands wherever the link points.
#[cfg(unix)]
#[test]
fn tar_symlink_cannot_redirect_a_write_outside_dest() {
    let sb = Sandbox::new("tar-symlink-abs");
    let archive = sb.archive("evil.tar");
    let outside = sb.outside.to_string_lossy().to_string();
    write_tar(&archive, |b| {
        b.append(
            &link_entry(tar::EntryType::Symlink, "evil", &outside),
            &[][..],
        )
        .unwrap();
        b.append(&file_entry("evil/owned.txt", 8), &b"ESCAPED!"[..])
            .unwrap();
    });

    let err = extract_into(&archive, &sb.dest);
    assert!(
        matches!(err, Err(Error::PathTraversal(_))),
        "expected the escape to be refused, got {err:?}"
    );
    sb.assert_nothing_escaped();
}

/// Same attack with a relative target, which is what actually shows up in the
/// wild since it survives being extracted anywhere.
#[cfg(unix)]
#[test]
fn tar_relative_symlink_cannot_redirect_a_write_outside_dest() {
    let sb = Sandbox::new("tar-symlink-rel");
    let archive = sb.archive("evil.tar");
    write_tar(&archive, |b| {
        b.append(
            &link_entry(tar::EntryType::Symlink, "evil", "../outside"),
            &[][..],
        )
        .unwrap();
        b.append(&file_entry("evil/owned.txt", 8), &b"ESCAPED!"[..])
            .unwrap();
    });

    let err = extract_into(&archive, &sb.dest);
    assert!(
        matches!(err, Err(Error::PathTraversal(_))),
        "expected the escape to be refused, got {err:?}"
    );
    sb.assert_nothing_escaped();
}

/// A hard link names a file *inside* the archive, so one pointing out of the
/// destination is always a lie.
#[test]
fn tar_hardlink_outside_dest_is_refused() {
    let sb = Sandbox::new("tar-hardlink");
    let secret = sb.outside.join("secret.txt");
    fs::write(&secret, b"private").unwrap();

    let archive = sb.archive("evil.tar");
    write_tar(&archive, |b| {
        b.append(
            &link_entry(tar::EntryType::Link, "grab.txt", "../outside/secret.txt"),
            &[][..],
        )
        .unwrap();
    });

    let err = extract_into(&archive, &sb.dest);
    assert!(
        matches!(err, Err(Error::PathTraversal(_))),
        "expected the hard link to be refused, got {err:?}"
    );
    assert!(!sb.dest.join("grab.txt").exists());
}

/// The guard must not break the ordinary case: links that stay inside the
/// destination are still restored as links, exactly as tar and bsdtar do.
#[cfg(unix)]
#[test]
fn tar_links_inside_dest_are_still_restored() {
    let sb = Sandbox::new("tar-good-links");
    let archive = sb.archive("good.tar");
    write_tar(&archive, |b| {
        b.append(&file_entry("sub/a.txt", 5), &b"hello"[..])
            .unwrap();
        b.append(
            &link_entry(tar::EntryType::Symlink, "link.txt", "sub/a.txt"),
            &[][..],
        )
        .unwrap();
        b.append(
            &link_entry(tar::EntryType::Link, "hard.txt", "sub/a.txt"),
            &[][..],
        )
        .unwrap();
    });

    extract_into(&archive, &sb.dest).unwrap();

    let link = sb.dest.join("link.txt");
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "symlink should have been restored as a symlink"
    );
    assert_eq!(fs::read_to_string(&link).unwrap(), "hello");
    assert_eq!(
        fs::read_to_string(sb.dest.join("hard.txt")).unwrap(),
        "hello"
    );
    sb.assert_nothing_escaped();
}

/// An absolute symlink that points out of the destination is stored verbatim —
/// that much matches GNU tar, and packaging tarballs rely on it — but it must
/// not become a usable door for the entries that follow. The previous test
/// proves the door is shut; this one proves the link itself survives.
#[cfg(unix)]
#[test]
fn tar_symlink_pointing_outside_is_created_but_leads_nowhere_useful() {
    let sb = Sandbox::new("tar-symlink-alone");
    let archive = sb.archive("link.tar");
    write_tar(&archive, |b| {
        b.append(&link_entry(tar::EntryType::Symlink, "etc", "/etc"), &[][..])
            .unwrap();
    });

    extract_into(&archive, &sb.dest).unwrap();
    let link = sb.dest.join("etc");
    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("/etc"));
}

// ─────────── the same hazard, from a symlink already on disk ───────────

/// The symlink does not have to come from the archive. A previous extraction,
/// or an attacker with write access to the destination, can leave one there.
/// Every format goes through the same guard, so ZIP is covered too.
#[cfg(unix)]
#[test]
fn zip_will_not_descend_through_a_symlink_already_in_dest() {
    let sb = Sandbox::new("zip-planted-dir");
    std::os::unix::fs::symlink(&sb.outside, sb.dest.join("sub")).unwrap();

    let archive = sb.archive("payload.zip");
    write_zip(&archive, &[("sub/owned.txt", b"ESCAPED!")]);

    let err = extract_into(&archive, &sb.dest);
    assert!(
        matches!(err, Err(Error::PathTraversal(_))),
        "expected the planted symlink to be refused, got {err:?}"
    );
    sb.assert_nothing_escaped();
}

#[cfg(windows)]
#[test]
fn zip_refuses_a_directory_junction_inside_the_destination() {
    let root = tempfile::tempdir().unwrap();
    let dest = root.path().join("dest");
    let outside = root.path().join("outside");
    fs::create_dir(&dest).unwrap();
    fs::create_dir(&outside).unwrap();
    let junction = std::process::Command::new("cmd.exe")
        .current_dir(root.path())
        .args(["/d", "/c", "mklink", "/J", r"dest\sub", "outside"])
        .output()
        .unwrap();
    assert!(junction.status.success(), "{junction:?}");
    assert_eq!(
        fs::canonicalize(dest.join("sub")).unwrap(),
        fs::canonicalize(&outside).unwrap()
    );

    let archive = root.path().join("payload.zip");
    write_zip(&archive, &[("sub/file.txt", b"payload")]);
    let result = extract_into(&archive, &dest);
    assert!(matches!(result, Err(Error::PathTraversal(_))), "{result:?}");
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

/// A symlink sitting where a *file* is about to be written must be replaced,
/// not written through. `exists()` cannot see this coming when the link is
/// dangling, which is why the guard uses `symlink_metadata`.
#[cfg(unix)]
#[test]
fn extraction_replaces_a_symlink_at_the_leaf_instead_of_following_it() {
    let sb = Sandbox::new("zip-planted-leaf");
    let secret = sb.outside.join("secret.txt");
    fs::write(&secret, b"private").unwrap();
    std::os::unix::fs::symlink(&secret, sb.dest.join("a.txt")).unwrap();

    let archive = sb.archive("payload.zip");
    write_zip(&archive, &[("a.txt", b"from the archive")]);
    extract_into(&archive, &sb.dest).unwrap();

    assert_eq!(
        fs::read_to_string(&secret).unwrap(),
        "private",
        "the write followed the symlink out of the destination"
    );
    let written = sb.dest.join("a.txt");
    assert!(!fs::symlink_metadata(&written)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read_to_string(&written).unwrap(), "from the archive");
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for (name, data) in entries {
        w.start_file::<_, ()>(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap();
}

// ─────────── Zip Bomb / resource limits, reserved names, tar streaming ───────────

#[test]
fn defaults_bound_extraction_and_preserve_existing_files() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("a.zip");
    write_zip(&archive, &[("existing.txt", b"incoming")]);
    let file = dir.path().join("existing.txt");
    fs::write(&file, "original").unwrap();
    let mut opts = ExtractOptions::new(dir.path());
    assert_eq!(opts.limits.max_total_bytes, Some(64 << 30));
    assert_eq!(opts.limits.max_file_bytes, Some(32 << 30));
    assert_eq!(opts.limits.max_entries, Some(1_000_000));
    assert!(!opts.overwrite);
    assert!(extract(&archive, &opts, None).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "original");
    opts.overwrite = true;
    extract(&archive, &opts, None).unwrap();
    assert_eq!(fs::read_to_string(file).unwrap(), "incoming");
}

#[test]
fn sanitizes_windows_illegal_chars_reserved_names_and_ads() {
    let cases: &[(&str, &str)] = &[
        ("工程文件/kml/5:条线.kml", "工程文件/kml/5_条线.kml"),
        ("CON", "_CON"),
        ("sub/NUL.txt", "sub/_NUL.txt"),
        ("dir/com1.log", "dir/_com1.log"),
        ("LPT9", "_LPT9"),
        ("aux.rs", "_aux.rs"),
        ("file.txt:evil_stream", "file.txt_evil_stream"),
        ("trailing_dot.", "trailing_dot_"),
        ("trailing_space ", "trailing_space_"),
        ("a*b?c\"d<e>f|g.txt", "a_b_c_d_e_f_g.txt"),
    ];

    for (i, (raw, win_expected)) in cases.iter().enumerate() {
        let sb = Sandbox::new(&format!("sanitize-{i}"));
        let archive = sb.archive("cross_os.zip");
        write_zip(&archive, &[(raw, b"payload")]);
        let rep = extract_into(&archive, &sb.dest)
            .unwrap_or_else(|e| panic!("expected '{raw}' to sanitize and extract, got {e:?}"));
        assert_eq!(rep.files_written, 1);

        let expected_rel = if cfg!(windows) { *win_expected } else { *raw };
        let expected_path = sb.dest.join(expected_rel);
        assert_eq!(
            fs::read(&expected_path).unwrap_or_else(|e| panic!(
                "expected sanitized file '{}' for '{raw}': {e}",
                expected_path.display()
            )),
            b"payload"
        );
        // For ADS input, ensure no bare base file was created.
        if *raw == "file.txt:evil_stream" {
            assert!(!sb.dest.join("file.txt").exists());
        }
        sb.assert_nothing_escaped();
    }
}

#[test]
fn rejects_drive_prefix_absolute_and_null_paths() {
    for (i, bad) in [
        "/etc/passwd",
        "\\\\server\\share\\evil.txt",
        "C:/Windows/evil.txt",
        "C:\\Windows\\evil.txt",
        "a\0b.txt",
    ]
    .iter()
    .enumerate()
    {
        let sb = Sandbox::new(&format!("traversal-{i}"));
        let archive = sb.archive("evil.zip");
        write_zip(&archive, &[(bad, b"payload")]);
        let err = extract_into(&archive, &sb.dest);
        assert!(
            matches!(err, Err(Error::PathTraversal(_))),
            "expected '{bad}' to be refused, got {err:?}"
        );
        sb.assert_nothing_escaped();
    }
}

#[test]
fn allows_legitimate_dotfiles_and_nested_names() {
    let sb = Sandbox::new("good-dotfiles");
    let archive = sb.archive("good.zip");
    write_zip(
        &archive,
        &[
            (".gitignore", b"target/\n"),
            ("src/.env.example", b"OK=1\n"),
        ],
    );
    let rep = extract_into(&archive, &sb.dest).unwrap();
    assert_eq!(rep.files_written, 2);
}

#[test]
fn enforces_zip_bomb_total_and_per_file_byte_limits_and_cleans_partial() {
    let sb = Sandbox::new("zip-bomb-bytes");
    let archive = sb.archive("bomb.zip");
    let payload = vec![b'Z'; 512 * 1024]; // 512 KiB
    write_zip(&archive, &[("a.bin", &payload), ("b.bin", &payload)]);

    // Per-file limit: 256 KiB -> fails on first entry and removes partial a.bin.
    let mut opts = ExtractOptions::new(&sb.dest);
    opts.overwrite = true;
    opts.limits = ExtractLimits {
        max_total_bytes: Some(10 * 1024 * 1024),
        max_file_bytes: Some(256 * 1024),
        max_entries: Some(100),
    };
    let err = extract(&archive, &opts, None);
    assert!(
        matches!(err, Err(Error::ResourceLimit(_))),
        "expected per-file ResourceLimit, got {err:?}"
    );
    assert!(
        !sb.dest.join("a.bin").exists(),
        "partial file a.bin must be removed"
    );
    assert!(
        !sb.dest.join("b.bin").exists(),
        "partial file b.bin must be removed"
    );

    // Cumulative limit: 700 KiB -> at most one 512 KiB file can complete (in either
    // order under parallel ZIP extraction), and no partial file may remain on disk.
    let mut opts2 = ExtractOptions::new(&sb.dest);
    opts2.overwrite = true;
    opts2.limits = ExtractLimits {
        max_total_bytes: Some(700 * 1024),
        max_file_bytes: Some(1024 * 1024),
        max_entries: Some(100),
    };
    let err2 = extract(&archive, &opts2, None);
    assert!(
        matches!(err2, Err(Error::ResourceLimit(_))),
        "expected total ResourceLimit, got {err2:?}"
    );
    let mut completed = 0usize;
    for name in ["a.bin", "b.bin"] {
        let p = sb.dest.join(name);
        if p.exists() {
            let len = std::fs::metadata(&p).unwrap().len();
            assert_eq!(
                len,
                payload.len() as u64,
                "partial file {name} must be removed (found {len} bytes)"
            );
            completed += 1;
        }
    }
    assert!(
        completed <= 1,
        "at most one 512 KiB file may complete within 700 KiB cumulative limit, found {completed}"
    );
}

#[test]
fn enforces_max_entries_limit() {
    let sb = Sandbox::new("zip-bomb-entries");
    let archive = sb.archive("many.zip");
    write_zip(
        &archive,
        &[
            ("1.txt", b"a"),
            ("2.txt", b"b"),
            ("3.txt", b"c"),
            ("4.txt", b"d"),
        ],
    );
    let mut opts = ExtractOptions::new(&sb.dest);
    opts.overwrite = true;
    opts.limits = ExtractLimits {
        max_total_bytes: Some(1024 * 1024),
        max_file_bytes: Some(1024 * 1024),
        max_entries: Some(3),
    };
    let err = extract(&archive, &opts, None);
    assert!(
        matches!(err, Err(Error::ResourceLimit(_))),
        "expected max_entries ResourceLimit, got {err:?}"
    );
}

#[test]
fn tar_rejects_fifo_and_supports_streaming_limits_and_cancel() {
    let sb = Sandbox::new("tar-hardened");

    // 1. FIFO special node is refused.
    let fifo_tar = sb.archive("fifo.tar");
    write_tar(&fifo_tar, |b| {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Fifo);
        h.set_size(0);
        h.set_mode(0o644);
        h.set_path("pipe").unwrap();
        h.set_cksum();
        b.append(&h, &[][..]).unwrap();
    });
    assert!(extract_into(&fifo_tar, &sb.dest).is_err());
    assert!(!sb.dest.join("pipe").exists());

    // 2. Large tar entry enforces mid-file cancellation and deletes partial file.
    let big_tar = sb.archive("big.tar");
    let data = vec![b'T'; 1024 * 1024]; // 1 MiB -> multiple 128 KiB chunks
    write_tar(&big_tar, |b| {
        b.append(&file_entry("big.bin", data.len() as u64), &data[..])
            .unwrap();
    });
    let mut opts = ExtractOptions::new(&sb.dest);
    opts.overwrite = true;
    let mut ticks = 0usize;
    let mut cancel_cb = |_p: Progress| -> bool {
        ticks += 1;
        ticks < 2
    };
    let err = extract(&big_tar, &opts, Some(&mut cancel_cb));
    assert!(
        matches!(err, Err(Error::Cancelled)),
        "expected mid-file tar cancellation, got {err:?}"
    );
    assert!(
        ticks >= 2,
        "expected multiple intra-file progress ticks in tar"
    );
    assert!(
        !sb.dest.join("big.bin").exists(),
        "cancelled tar file must be cleaned"
    );

    // 3. Tar enforces ResourceLimit on uncompressed size.
    let mut lim_opts = ExtractOptions::new(&sb.dest);
    lim_opts.overwrite = true;
    lim_opts.limits = ExtractLimits {
        max_total_bytes: Some(256 * 1024),
        max_file_bytes: Some(256 * 1024),
        max_entries: Some(10),
    };
    let lim_err = extract(&big_tar, &lim_opts, None);
    assert!(
        matches!(lim_err, Err(Error::ResourceLimit(_))),
        "expected tar ResourceLimit, got {lim_err:?}"
    );
    assert!(!sb.dest.join("big.bin").exists());
}

#[test]
fn stream_extract_sanitizes_reserved_name_and_enforces_limits() {
    use std::io::Write;
    let sb = Sandbox::new("stream-safety");

    // Reserved Windows device name via .gz stream: `NUL.gz` -> `_NUL` on Windows (`NUL` on Unix).
    let nul_gz = sb.archive("NUL.gz");
    {
        let mut enc = flate2::write::GzEncoder::new(
            fs::File::create(&nul_gz).unwrap(),
            flate2::Compression::fast(),
        );
        enc.write_all(b"hi").unwrap();
        enc.finish().unwrap();
    }
    let rep = extract_into(&nul_gz, &sb.dest).unwrap();
    assert_eq!(rep.files_written, 1);
    let expected_name = if cfg!(windows) { "_NUL" } else { "NUL" };
    assert_eq!(fs::read(sb.dest.join(expected_name)).unwrap(), b"hi");

    // Gz bomb exceeding limit is stopped & removed.
    let bomb_gz = sb.archive("bomb.txt.gz");
    {
        let mut enc = flate2::write::GzEncoder::new(
            fs::File::create(&bomb_gz).unwrap(),
            flate2::Compression::best(),
        );
        enc.write_all(&vec![b'0'; 512 * 1024]).unwrap();
        enc.finish().unwrap();
    }
    let mut opts = ExtractOptions::new(&sb.dest);
    opts.overwrite = true;
    opts.limits = ExtractLimits {
        max_total_bytes: Some(128 * 1024),
        max_file_bytes: Some(128 * 1024),
        max_entries: Some(10),
    };
    let err2 = extract(&bomb_gz, &opts, None);
    assert!(
        matches!(err2, Err(Error::ResourceLimit(_))),
        "expected gz ResourceLimit, got {err2:?}"
    );
    assert!(!sb.dest.join("bomb.txt").exists());
}
