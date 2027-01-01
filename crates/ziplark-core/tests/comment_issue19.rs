//! Regression tests for GitHub Issue #19 (ZIP archive comment encoding detection
//! and explicit encoding override).

use std::fs;
use ziplark_core::{list, ListOptions};

fn build_zip_with_comment(entry_name: &[u8], comment: &[u8], utf8_flag: bool) -> Vec<u8> {
    let data = b"hello";
    let crc = crc32fast::hash(data);
    let flags: u16 = if utf8_flag { 0x0800 } else { 0 };
    let mut out = Vec::new();

    // Local file header
    out.extend_from_slice(b"PK\x03\x04");
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // Stored
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(entry_name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(entry_name);
    out.extend_from_slice(data);

    // Central directory header
    let cd_offset = out.len() as u32;
    out.extend_from_slice(b"PK\x01\x02");
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0x0021u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(entry_name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out.extend_from_slice(&0u16.to_le_bytes()); // disk start
    out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
    out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
    out.extend_from_slice(&0u32.to_le_bytes()); // local offset
    out.extend_from_slice(entry_name);

    // End of central directory with archive comment
    let cd_size = out.len() as u32 - cd_offset;
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);
    out
}

#[test]
fn zip_gbk_comment_decodes_in_auto_and_explicit_gbk_modes() {
    let tmp = tempfile::Builder::new()
        .prefix("ziplyn_issue19_zip_")
        .tempdir()
        .unwrap();

    // GBK bytes for "中文注释测试：解压密码 123456，欢迎使用本压缩包！"
    let expected = "中文注释测试：解压密码 123456，欢迎使用本压缩包！";
    let (gbk_comment, _, had_err) = encoding_rs::GBK.encode(expected);
    assert!(!had_err);

    // Case 1: ASCII entry + GBK archive comment
    let zip_ascii_entry = tmp.path().join("gbk_comment_ascii_entry.zip");
    fs::write(
        &zip_ascii_entry,
        build_zip_with_comment(b"readme.txt", &gbk_comment, false),
    )
    .unwrap();

    let info_auto = list(&zip_ascii_entry, &ListOptions::default()).unwrap();
    let comment_auto = info_auto
        .comment
        .as_deref()
        .expect("comment missing (auto)");
    assert!(
        !comment_auto.contains('\u{FFFD}'),
        "got replacement char: {comment_auto}"
    );
    assert_eq!(comment_auto, expected);

    let info_gbk = list(
        &zip_ascii_entry,
        &ListOptions {
            password: None,
            encoding: Some("gbk".into()),
        },
    )
    .unwrap();
    assert_eq!(info_gbk.comment.as_deref(), Some(expected));

    // Case 2: GBK entry + GBK archive comment share one decoder
    let (gbk_name, _, had_err) = encoding_rs::GBK.encode("说明文档.txt");
    assert!(!had_err);
    let zip_both = tmp.path().join("gbk_both.zip");
    fs::write(
        &zip_both,
        build_zip_with_comment(&gbk_name, &gbk_comment, false),
    )
    .unwrap();

    let info_both = list(&zip_both, &ListOptions::default()).unwrap();
    assert_eq!(info_both.entries[0].path, "说明文档.txt");
    assert_eq!(info_both.comment.as_deref(), Some(expected));
}

#[test]
fn zip_utf8_comment_and_empty_comment_behave_cleanly() {
    let tmp = tempfile::Builder::new()
        .prefix("ziplyn_issue19_utf8_")
        .tempdir()
        .unwrap();

    let utf8_zip = tmp.path().join("utf8.zip");
    fs::write(
        &utf8_zip,
        build_zip_with_comment(b"a.txt", "  注释测试\n第二行  ".as_bytes(), true),
    )
    .unwrap();
    let info = list(&utf8_zip, &ListOptions::default()).unwrap();
    assert_eq!(info.comment.as_deref(), Some("注释测试\n第二行"));

    let empty_zip = tmp.path().join("empty.zip");
    fs::write(
        &empty_zip,
        build_zip_with_comment(b"a.txt", b"   \r\n", true),
    )
    .unwrap();
    let info_empty = list(&empty_zip, &ListOptions::default()).unwrap();
    assert_eq!(info_empty.comment, None);
}
