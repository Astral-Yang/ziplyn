//! Regression tests for GitHub Issue #20 (local-timezone MS-DOS timestamps,
//! ZIP `0x000a` NTFS extra field priority, `list()`/`extract()` consistency,
//! and ZIP creation writing local MS-DOS + UTC `0x5455`).

use std::fs;
use std::path::Path;
use ziplark_core::{
    create, extract, list, unix_to_local_civil, CivilDateTime, CreateOptions, ExtractOptions,
    Format, ListOptions,
};

const WINDOWS_EPOCH_TO_UNIX_TICKS: i128 = 116_444_736_000_000_000;
const TICKS_PER_SEC: i128 = 10_000_000;

fn temp_dir(label: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("ziplyn_issue20_{label}_"))
        .tempdir()
        .unwrap()
}

fn unix_to_filetime(unix_secs: i64) -> u64 {
    ((i128::from(unix_secs) * TICKS_PER_SEC) + WINDOWS_EPOCH_TO_UNIX_TICKS) as u64
}

fn encode_dos(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> (u16, u16) {
    let date = (((year - 1980) as u16) << 9) | ((u16::from(month)) << 5) | u16::from(day);
    let time = (u16::from(hour) << 11) | (u16::from(minute) << 5) | u16::from(second / 2);
    (date, time)
}

fn decode_dos(date: u16, time: u16) -> CivilDateTime {
    CivilDateTime {
        year: ((date >> 9) & 0x7F) as i32 + 1980,
        month: ((date >> 5) & 0x0F) as u8,
        day: (date & 0x1F) as u8,
        hour: ((time >> 11) & 0x1F) as u8,
        minute: ((time >> 5) & 0x3F) as u8,
        second: ((time & 0x1F) * 2) as u8,
    }
}

fn disk_mtime_secs(path: &Path) -> i64 {
    let meta = fs::metadata(path).unwrap();
    filetime::FileTime::from_last_modification_time(&meta).unix_seconds()
}

fn build_ntfs_32_extra(mtime_ticks: u64) -> Vec<u8> {
    let mut payload = Vec::with_capacity(32);
    payload.extend_from_slice(&0u32.to_le_bytes()); // reserved
    payload.extend_from_slice(&0x0001u16.to_le_bytes()); // tag
    payload.extend_from_slice(&24u16.to_le_bytes()); // size (mtime + atime + ctime)
    payload.extend_from_slice(&mtime_ticks.to_le_bytes());
    payload.extend_from_slice(&mtime_ticks.to_le_bytes());
    payload.extend_from_slice(&mtime_ticks.to_le_bytes());

    let mut field = Vec::with_capacity(4 + payload.len());
    field.extend_from_slice(&0x000au16.to_le_bytes());
    field.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    field.extend_from_slice(&payload);
    field
}

fn build_ntfs_16_extra(mtime_ticks: u64) -> Vec<u8> {
    let mut payload = Vec::with_capacity(16);
    payload.extend_from_slice(&0u32.to_le_bytes()); // reserved
    payload.extend_from_slice(&0x0001u16.to_le_bytes()); // tag
    payload.extend_from_slice(&8u16.to_le_bytes()); // non-standard single-timestamp size
    payload.extend_from_slice(&mtime_ticks.to_le_bytes());

    let mut field = Vec::with_capacity(4 + payload.len());
    field.extend_from_slice(&0x000au16.to_le_bytes());
    field.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    field.extend_from_slice(&payload);
    field
}

fn build_ext_ts_extra(unix_secs: i32) -> Vec<u8> {
    let mut field = Vec::with_capacity(9);
    field.extend_from_slice(&0x5455u16.to_le_bytes());
    field.extend_from_slice(&5u16.to_le_bytes());
    field.push(0x01); // mod time flag
    field.extend_from_slice(&unix_secs.to_le_bytes());
    field
}

struct ZipSpec<'a> {
    name: &'a str,
    data: &'a [u8],
    dos_date: u16,
    dos_time: u16,
    extra: Vec<u8>,
}

fn build_zip(entries: &[ZipSpec<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut offsets = Vec::with_capacity(entries.len());

    for e in entries {
        let local_offset = out.len() as u32;
        let crc = crc32fast::hash(e.data);
        offsets.push((local_offset, crc));

        let name = e.name.as_bytes();
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8
        out.extend_from_slice(&0u16.to_le_bytes()); // Stored
        out.extend_from_slice(&e.dos_time.to_le_bytes());
        out.extend_from_slice(&e.dos_date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(e.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(e.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(e.extra.len() as u16).to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&e.extra);
        out.extend_from_slice(e.data);
    }

    let cd_offset = out.len() as u32;
    for (e, &(local_offset, crc)) in entries.iter().zip(offsets.iter()) {
        let name = e.name.as_bytes();
        out.extend_from_slice(b"PK\x01\x02");
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8
        out.extend_from_slice(&0u16.to_le_bytes()); // Stored
        out.extend_from_slice(&e.dos_time.to_le_bytes());
        out.extend_from_slice(&e.dos_date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(e.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(e.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(e.extra.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk start
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&local_offset.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&e.extra);
    }

    let cd_size = out.len() as u32 - cd_offset;
    let count = entries.len() as u16;
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Build a minimal uncompressed (`TYPE_NONE`) Microsoft Cabinet archive containing one file.
fn build_cab(name: &str, data: &[u8], dos_date: u16, dos_time: u16) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let coff_files: u32 = 36 + 8; // CFHEADER (36) + 1 CFFOLDER (8)
    let cffiles_len: u32 = 16 + name_bytes.len() as u32 + 1;
    let data_offset: u32 = coff_files + cffiles_len;
    let cb_cabinet: u32 = data_offset + 8 + data.len() as u32;

    let mut out = Vec::with_capacity(cb_cabinet as usize);
    // CFHEADER (36 bytes)
    out.extend_from_slice(b"MSCF");
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved1
    out.extend_from_slice(&cb_cabinet.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved2
    out.extend_from_slice(&coff_files.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved3
    out.push(3); // versionMinor
    out.push(1); // versionMajor
    out.extend_from_slice(&1u16.to_le_bytes()); // cFolders
    out.extend_from_slice(&1u16.to_le_bytes()); // cFiles
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // setID
    out.extend_from_slice(&0u16.to_le_bytes()); // iCabinet

    // CFFOLDER (8 bytes)
    out.extend_from_slice(&data_offset.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // cCFData
    out.extend_from_slice(&0u16.to_le_bytes()); // typeCompress = TYPE_NONE

    // CFFILE (16 bytes + NUL-terminated name)
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // cbFile
    out.extend_from_slice(&0u32.to_le_bytes()); // uoffFolderStart
    out.extend_from_slice(&0u16.to_le_bytes()); // iFolder
    out.extend_from_slice(&dos_date.to_le_bytes());
    out.extend_from_slice(&dos_time.to_le_bytes());
    out.extend_from_slice(&0x80u16.to_le_bytes()); // UTF-8 name flag
    out.extend_from_slice(name_bytes);
    out.push(0);

    // CFDATA (8 bytes + payload)
    out.extend_from_slice(&0u32.to_le_bytes()); // csum (unused by reader)
    out.extend_from_slice(&(data.len() as u16).to_le_bytes()); // cbData
    out.extend_from_slice(&(data.len() as u16).to_le_bytes()); // cbUncomp
    out.extend_from_slice(data);
    out
}

fn parse_first_zip_timestamps(
    bytes: &[u8],
) -> (CivilDateTime, Option<i64>, CivilDateTime, Option<i64>) {
    fn parse_ext_ts(extra: &[u8]) -> Option<i64> {
        let mut pos = 0;
        while pos + 4 <= extra.len() {
            let id = u16::from_le_bytes([extra[pos], extra[pos + 1]]);
            let size = u16::from_le_bytes([extra[pos + 2], extra[pos + 3]]) as usize;
            let data = &extra[pos + 4..pos + 4 + size];
            if id == 0x5455 && data.len() >= 5 && (data[0] & 0x01) != 0 {
                return Some(i64::from(i32::from_le_bytes([
                    data[1], data[2], data[3], data[4],
                ])));
            }
            pos += 4 + size;
        }
        None
    }

    assert_eq!(&bytes[0..4], b"PK\x03\x04");
    let local_time = u16::from_le_bytes([bytes[10], bytes[11]]);
    let local_date = u16::from_le_bytes([bytes[12], bytes[13]]);
    let local_name_len = u16::from_le_bytes([bytes[26], bytes[27]]) as usize;
    let local_extra_len = u16::from_le_bytes([bytes[28], bytes[29]]) as usize;
    let local_extra_start = 30 + local_name_len;
    let local_ext_ts = parse_ext_ts(&bytes[local_extra_start..local_extra_start + local_extra_len]);

    let cd_pos = bytes
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .expect("central directory header missing");
    let cd_time = u16::from_le_bytes([bytes[cd_pos + 12], bytes[cd_pos + 13]]);
    let cd_date = u16::from_le_bytes([bytes[cd_pos + 14], bytes[cd_pos + 15]]);
    let cd_name_len = u16::from_le_bytes([bytes[cd_pos + 28], bytes[cd_pos + 29]]) as usize;
    let cd_extra_len = u16::from_le_bytes([bytes[cd_pos + 30], bytes[cd_pos + 31]]) as usize;
    let cd_extra_start = cd_pos + 46 + cd_name_len;
    let cd_ext_ts = parse_ext_ts(&bytes[cd_extra_start..cd_extra_start + cd_extra_len]);

    (
        decode_dos(local_date, local_time),
        local_ext_ts,
        decode_dos(cd_date, cd_time),
        cd_ext_ts,
    )
}

#[test]
fn pure_dos_zip_list_and_extract_match_local_time() {
    let tmp = temp_dir("pure_dos");
    let (dos_date, dos_time) = encode_dos(2024, 6, 15, 14, 30, 40);
    let archive_bytes = build_zip(&[ZipSpec {
        name: "plain.txt",
        data: b"hello",
        dos_date,
        dos_time,
        extra: Vec::new(),
    }]);
    let archive_path = tmp.path().join("dos.zip");
    fs::write(&archive_path, archive_bytes).unwrap();

    let info = list(&archive_path, &ListOptions::default()).unwrap();
    let listed = info.entries[0]
        .modified
        .expect("modified should be present");

    let dest = tmp.path().join("out");
    extract(&archive_path, &ExtractOptions::new(&dest), None).unwrap();
    let extracted = disk_mtime_secs(&dest.join("plain.txt"));

    assert_eq!(listed, extracted, "list() and extract() mtime must match");
    assert_eq!(
        unix_to_local_civil(listed),
        Some(CivilDateTime {
            year: 2024,
            month: 6,
            day: 15,
            hour: 14,
            minute: 30,
            second: 40,
        })
    );
}

#[test]
fn zip_ntfs_and_extended_timestamp_precedence_on_list_and_extract() {
    let tmp = temp_dir("precedence");
    let (dos_date, dos_time) = encode_dos(2020, 1, 1, 0, 0, 0);

    let ntfs32_utc = 1_710_058_520; // 2024-03-10 08:15:20 UTC
    let ntfs16_utc = 1_710_062_430; // 2024-03-10 09:20:30 UTC
    let ext_ts_utc = 1_700_000_000; // 2023-11-14 22:13:20 UTC

    let mut both_32 = build_ext_ts_extra(ext_ts_utc as i32);
    both_32.extend_from_slice(&build_ntfs_32_extra(unix_to_filetime(ntfs32_utc)));

    let mut both_16 = build_ext_ts_extra(ext_ts_utc as i32);
    both_16.extend_from_slice(&build_ntfs_16_extra(unix_to_filetime(ntfs16_utc)));

    let mut zero_ntfs_with_ext = build_ntfs_32_extra(0);
    zero_ntfs_with_ext.extend_from_slice(&build_ext_ts_extra(ext_ts_utc as i32));

    let archive_bytes = build_zip(&[
        ZipSpec {
            name: "ntfs32_only.txt",
            data: b"1",
            dos_date,
            dos_time,
            extra: build_ntfs_32_extra(unix_to_filetime(ntfs32_utc)),
        },
        ZipSpec {
            name: "ntfs16_only.txt",
            data: b"2",
            dos_date,
            dos_time,
            extra: build_ntfs_16_extra(unix_to_filetime(ntfs16_utc)),
        },
        ZipSpec {
            name: "both_32.txt",
            data: b"3",
            dos_date,
            dos_time,
            extra: both_32,
        },
        ZipSpec {
            name: "both_16.txt",
            data: b"4",
            dos_date,
            dos_time,
            extra: both_16,
        },
        ZipSpec {
            name: "zero_ntfs.txt",
            data: b"5",
            dos_date,
            dos_time,
            extra: zero_ntfs_with_ext,
        },
        ZipSpec {
            name: "ext_only.txt",
            data: b"6",
            dos_date,
            dos_time,
            extra: build_ext_ts_extra(ext_ts_utc as i32),
        },
    ]);

    let archive_path = tmp.path().join("precedence.zip");
    fs::write(&archive_path, archive_bytes).unwrap();

    let expected = [
        ("ntfs32_only.txt", ntfs32_utc),
        ("ntfs16_only.txt", ntfs16_utc),
        ("both_32.txt", ntfs32_utc),
        ("both_16.txt", ntfs16_utc),
        ("zero_ntfs.txt", ext_ts_utc),
        ("ext_only.txt", ext_ts_utc),
    ];

    let info = list(&archive_path, &ListOptions::default()).unwrap();
    let dest = tmp.path().join("out");
    extract(&archive_path, &ExtractOptions::new(&dest), None).unwrap();

    for (name, want) in expected {
        let entry = info.entries.iter().find(|e| e.path == name).unwrap();
        assert_eq!(entry.modified, Some(want), "list() mismatch for {name}");
        assert_eq!(
            disk_mtime_secs(&dest.join(name)),
            want,
            "extract() mismatch for {name}"
        );
    }
}

#[test]
fn ziplyn_create_zip_writes_local_dos_and_utc_extended_timestamp() {
    let tmp = temp_dir("create_zip");
    let src = tmp.path().join("sample.txt");
    fs::write(&src, b"timestamp test").unwrap();

    let target_utc = 1_721_046_610; // 2024-07-15 12:30:10 UTC (even second)
    let ft = filetime::FileTime::from_unix_time(target_utc, 0);
    filetime::set_file_times(&src, ft, ft).unwrap();

    let archive_path = tmp.path().join("created.zip");
    create(
        &archive_path,
        &[src],
        &CreateOptions::new(Format::Zip),
        None,
    )
    .unwrap();

    let bytes = fs::read(&archive_path).unwrap();
    let (local_dos, local_ext, cd_dos, cd_ext) = parse_first_zip_timestamps(&bytes);
    let expected_local = unix_to_local_civil(target_utc).unwrap();

    assert_eq!(
        local_dos, expected_local,
        "local header DOS time must be local"
    );
    assert_eq!(cd_dos, expected_local, "CD header DOS time must be local");
    assert_eq!(local_ext, Some(target_utc), "local 0x5455 must be UTC");
    assert_eq!(cd_ext, Some(target_utc), "CD 0x5455 must be UTC");

    let info = list(&archive_path, &ListOptions::default()).unwrap();
    assert_eq!(info.entries[0].modified, Some(target_utc));

    let dest = tmp.path().join("out");
    extract(&archive_path, &ExtractOptions::new(&dest), None).unwrap();
    assert_eq!(disk_mtime_secs(&dest.join("sample.txt")), target_utc);
}

#[test]
fn cab_dos_timestamp_list_and_extract_match_local_time() {
    let tmp = temp_dir("cab_dos");
    let (dos_date, dos_time) = encode_dos(2024, 6, 15, 14, 30, 40);
    let cab_bytes = build_cab("hello.txt", b"cab payload", dos_date, dos_time);
    let cab_path = tmp.path().join("test.cab");
    fs::write(&cab_path, cab_bytes).unwrap();

    let info = list(&cab_path, &ListOptions::default()).unwrap();
    let listed = info.entries[0].modified.expect("CAB modified missing");

    let dest = tmp.path().join("out");
    extract(&cab_path, &ExtractOptions::new(&dest), None).unwrap();
    let extracted = disk_mtime_secs(&dest.join("hello.txt"));

    assert_eq!(listed, extracted);
    assert_eq!(
        unix_to_local_civil(listed),
        Some(CivilDateTime {
            year: 2024,
            month: 6,
            day: 15,
            hour: 14,
            minute: 30,
            second: 40,
        })
    );
}

#[cfg(unix)]
#[test]
fn unix_zip_and_cab_timestamps_under_non_utc_tz_and_dst() {
    if let Ok(mode) = std::env::var("ZIPLYN_TEST_INTEGRATION_TZ") {
        let tmp = temp_dir(&format!("tz_{mode}"));
        let winter_utc = 1_705_321_810; // 2024-01-15 12:30:10 UTC
        let summer_utc = 1_721_046_610; // 2024-07-15 12:30:10 UTC

        let (winter_local, summer_local) = match mode.as_str() {
            "shanghai" => ((2024, 1, 15, 20, 30, 10), (2024, 7, 15, 20, 30, 10)),
            "newyork" => ((2024, 1, 15, 7, 30, 10), (2024, 7, 15, 8, 30, 10)),
            other => panic!("unexpected mode: {other}"),
        };

        let (w_date, w_time) = encode_dos(
            winter_local.0,
            winter_local.1,
            winter_local.2,
            winter_local.3,
            winter_local.4,
            winter_local.5,
        );
        let (s_date, s_time) = encode_dos(
            summer_local.0,
            summer_local.1,
            summer_local.2,
            summer_local.3,
            summer_local.4,
            summer_local.5,
        );

        // Pure DOS ZIP (winter & summer)
        let dos_zip = tmp.path().join("dos.zip");
        fs::write(
            &dos_zip,
            build_zip(&[
                ZipSpec {
                    name: "winter.txt",
                    data: b"w",
                    dos_date: w_date,
                    dos_time: w_time,
                    extra: Vec::new(),
                },
                ZipSpec {
                    name: "summer.txt",
                    data: b"s",
                    dos_date: s_date,
                    dos_time: s_time,
                    extra: Vec::new(),
                },
            ]),
        )
        .unwrap();
        let info = list(&dos_zip, &ListOptions::default()).unwrap();
        let dest = tmp.path().join("out_zip");
        extract(&dos_zip, &ExtractOptions::new(&dest), None).unwrap();
        assert_eq!(info.entries[0].modified, Some(winter_utc));
        assert_eq!(info.entries[1].modified, Some(summer_utc));
        assert_eq!(disk_mtime_secs(&dest.join("winter.txt")), winter_utc);
        assert_eq!(disk_mtime_secs(&dest.join("summer.txt")), summer_utc);

        // Ziplyn create() ZIP writes local DOS header + UTC 0x5455
        let src = tmp.path().join("created_src.txt");
        fs::write(&src, b"dst").unwrap();
        let ft = filetime::FileTime::from_unix_time(summer_utc, 0);
        filetime::set_file_times(&src, ft, ft).unwrap();
        let created_zip = tmp.path().join("created.zip");
        create(&created_zip, &[src], &CreateOptions::new(Format::Zip), None).unwrap();
        let bytes = fs::read(&created_zip).unwrap();
        let (local_dos, local_ext, cd_dos, cd_ext) = parse_first_zip_timestamps(&bytes);
        let expected_summer_civil = CivilDateTime {
            year: summer_local.0,
            month: summer_local.1,
            day: summer_local.2,
            hour: summer_local.3,
            minute: summer_local.4,
            second: summer_local.5,
        };
        assert_eq!(local_dos, expected_summer_civil);
        assert_eq!(cd_dos, expected_summer_civil);
        assert_eq!(local_ext, Some(summer_utc));
        assert_eq!(cd_ext, Some(summer_utc));

        // CAB winter & summer
        for (label, date, time, want) in [
            ("w", w_date, w_time, winter_utc),
            ("s", s_date, s_time, summer_utc),
        ] {
            let cab_path = tmp.path().join(format!("{label}.cab"));
            fs::write(&cab_path, build_cab("f.txt", b"cab", date, time)).unwrap();
            let cab_info = list(&cab_path, &ListOptions::default()).unwrap();
            assert_eq!(cab_info.entries[0].modified, Some(want));
            let cab_dest = tmp.path().join(format!("out_cab_{label}"));
            extract(&cab_path, &ExtractOptions::new(&cab_dest), None).unwrap();
            assert_eq!(disk_mtime_secs(&cab_dest.join("f.txt")), want);
        }
        return;
    }

    let exe = std::env::current_exe().unwrap();
    for (mode, tz) in [
        ("shanghai", "Asia/Shanghai"),
        ("newyork", "America/New_York"),
    ] {
        let status = std::process::Command::new(&exe)
            .args([
                "--exact",
                "unix_zip_and_cab_timestamps_under_non_utc_tz_and_dst",
                "--nocapture",
            ])
            .env("TZ", tz)
            .env("ZIPLYN_TEST_INTEGRATION_TZ", mode)
            .status()
            .unwrap();
        assert!(status.success(), "TZ={tz} subprocess failed: {status}");
    }
}
