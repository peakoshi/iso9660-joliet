#[path = "../examples/support/mod.rs"]
mod support;

use iso9660_joliet::{
    EntryKind, Error, IoError, Iso9660, JolietEncoding, Limit, Limits, NameMatching, Namespace,
    Options, ReadAt, Selection,
};
use support::{
    BLOCK, BLOCKS, FIRST_SECTION, JOLIET_CHILD, JOLIET_ROOT, LAST_SECTION, PRIMARY_ROOT,
    identifier, image, put_u16, put_u32, sector, write_record,
};

fn options(limits: Limits) -> Options {
    Options {
        limits,
        ..Options::default()
    }
}

fn open(image: &[u8]) -> Iso9660<&[u8]> {
    Iso9660::open(image).unwrap()
}

fn record_at(image: &mut [u8], block: usize, index: usize) -> &mut [u8] {
    let mut records = sector(image, block);
    for _ in 0..index {
        let length = usize::from(records[0]);
        records = &mut records[length..];
    }
    let length = usize::from(records[0]);
    assert!(length >= 34);
    &mut records[..length]
}

fn rename(record: &mut [u8], id: &[u8]) {
    assert!((33 + id.len()).next_multiple_of(2) <= record.len());
    record[32] = id.len() as u8;
    record[33..].fill(0);
    record[33..33 + id.len()].copy_from_slice(id);
}

fn root_error(image: &[u8]) -> Error {
    let mut iso = open(image);
    iso.read_dir(&iso.root().clone()).unwrap_err()
}

fn open_error(image: &[u8]) -> Error {
    Iso9660::open(image)
        .err()
        .expect("malformed descriptors must fail during open")
}

#[test]
fn uses_primary_fallback_and_selects_joliet_with_exact_lookup() {
    let primary = image(false);
    let mut iso = open(&primary);
    assert_eq!(iso.namespace(), Namespace::Primary);
    let intro = iso.lookup("INTRO.TXT").unwrap();
    assert_eq!(
        iso.read_file(&intro).unwrap(),
        b"Hello from a synthetic image.\n"
    );
    assert_eq!(iso.lookup("intro.txt").unwrap_err(), Error::NotFound);
    assert_eq!(iso.lookup("/").unwrap().kind(), EntryKind::Directory);
    assert_eq!(iso.lookup("").unwrap().name(), "");

    let require_joliet = Options {
        selection: Selection::RequireJoliet,
        ..Options::default()
    };
    assert_eq!(
        Iso9660::open_with_options(primary.as_slice(), require_joliet).err(),
        Some(Error::Unsupported("image has no Joliet hierarchy"))
    );

    let dual = image(true);
    let mut iso = Iso9660::open_with_options(dual.as_slice(), require_joliet).unwrap();
    assert_eq!(
        iso.namespace(),
        Namespace::Joliet {
            level: 3,
            encoding: JolietEncoding::Ucs2
        }
    );
    let mut visited = Vec::new();
    iso.walk(|path, entry| {
        visited.push((path.to_owned(), entry.kind()));
        Ok(())
    })
    .unwrap();
    assert_eq!(
        visited,
        [
            ("Café".into(), EntryKind::Directory),
            ("Café/要約.txt".into(), EntryKind::File),
            ("EMPTY".into(), EntryKind::File),
            ("salut.txt".into(), EntryKind::File),
            ("測定.bin".into(), EntryKind::File),
        ]
    );
    let note = iso.lookup("/Café/要約.txt").unwrap();
    assert_eq!(iso.read_file(&note).unwrap(), b"A line from the archive.\n");
    assert_eq!(iso.lookup("SALUT.TXT").unwrap_err(), Error::NotFound);
    assert_eq!(
        iso.walk(|_, _| Err(Error::InvalidPath)),
        Err(Error::InvalidPath)
    );

    let force_primary = Options {
        selection: Selection::Primary,
        ..Options::default()
    };
    let mut iso = Iso9660::open_with_options(dual.as_slice(), force_primary).unwrap();
    assert_eq!(iso.namespace(), Namespace::Primary);
    assert!(iso.lookup("ARCHIVE/NOTES.TXT").is_ok());
    assert_eq!(iso.lookup("Café").unwrap_err(), Error::NotFound);
}

#[test]
fn selects_highest_recognized_joliet_level_across_the_descriptor_set() {
    let mut data = image(true);
    let table = sector(&mut data, 19).to_vec();
    sector(&mut data, 34).copy_from_slice(&table);
    sector(&mut data, 16)[140..144].copy_from_slice(&34u32.to_le_bytes());
    let terminator = sector(&mut data, 18).to_vec();
    sector(&mut data, 19).copy_from_slice(&terminator);
    let supplementary = sector(&mut data, 17).to_vec();
    sector(&mut data, 18).copy_from_slice(&supplementary);
    sector(&mut data, 18)[90] = b'C';
    assert!(matches!(
        open(&data).namespace(),
        Namespace::Joliet { level: 3, .. }
    ));

    sector(&mut data, 17)[90] = b'@';
    assert!(matches!(
        open(&data).namespace(),
        Namespace::Joliet { level: 2, .. }
    ));
    sector(&mut data, 18)[90] = b'A';
    assert!(matches!(
        open(&data).namespace(),
        Namespace::Joliet { level: 1, .. }
    ));
}

#[test]
fn ranges_cross_extents_and_leave_the_buffer_tail_untouched() {
    for joliet in [false, true] {
        let data = image(joliet);
        let mut iso = open(&data);
        let name = if joliet { "測定.bin" } else { "REPORT.BIN" };
        let entry = iso.lookup(name).unwrap();
        assert_eq!(entry.extents().len(), 2);
        assert_eq!(entry.extents()[0].logical_block(), 29);
        assert_eq!(entry.extents()[0].byte_offset(), 29 * BLOCK as u64);
        assert_eq!(entry.extents()[1].logical_block(), 31);
        assert_eq!(entry.extents()[1].byte_len() as usize, LAST_SECTION.len());

        let expected = [FIRST_SECTION.as_slice(), LAST_SECTION].concat();
        assert_eq!(entry.size() as usize, expected.len());
        assert_eq!(iso.read_file(&entry).unwrap(), expected);
        let mut out = [0; 4];
        assert_eq!(
            iso.read_range_into(&entry, BLOCK as u64 - 2, &mut out),
            Ok(4)
        );
        assert_eq!(&out, b"~~wr");
        assert_eq!(
            iso.read_range_into(&entry, BLOCK as u64 + 4, &mut out),
            Ok(1)
        );
        assert_eq!(&out, b"\n~wr");
        assert_eq!(iso.read_range_into(&entry, u64::MAX, &mut out), Ok(0));
        assert_eq!(iso.read_range_into(&entry, 0, &mut []), Ok(0));

        let empty = iso.lookup("EMPTY").unwrap();
        assert_eq!(iso.read_range_into(&empty, 0, &mut out), Ok(0));
        assert_eq!(iso.read_file(&empty).unwrap(), b"");

        let mut random = 0xaee2_9ec1;
        for _ in 0..256 {
            let offset = next(&mut random) as usize % (expected.len() + 8);
            let width = next(&mut random) as usize % 51;
            let mut buffer = vec![0xFF; width];
            let want = width.min(expected.len().saturating_sub(offset));
            assert_eq!(
                iso.read_range_into(&entry, offset as u64, &mut buffer),
                Ok(want)
            );
            if want != 0 {
                assert_eq!(buffer[..want], expected[offset..offset + want]);
            }
            assert!(buffer[want..].iter().all(|&byte| byte == 0xFF));
        }
    }
}

#[test]
fn handles_are_scoped_to_each_open_image_and_kind() {
    let data = image(true);
    let mut first = open(&data);
    let retained = first.lookup("salut.txt").unwrap();
    let root = first.root().clone();
    let mut second = open(&data);
    assert_eq!(second.read_dir(&root).unwrap_err(), Error::ForeignEntry);
    assert_eq!(
        second.read_range_into(&retained, 0, &mut []),
        Err(Error::ForeignEntry)
    );
    assert_eq!(first.read_dir(&retained).unwrap_err(), Error::NotDirectory);
    assert_eq!(first.read_file(&root), Err(Error::NotFile));
    assert_eq!(
        first.lookup("salut.txt/child").unwrap_err(),
        Error::NotDirectory
    );
    drop(first);
    assert_eq!(second.read_file(&retained), Err(Error::ForeignEntry));
}

#[test]
fn detects_name_ambiguity_after_normalization_or_case_folding() {
    let mut data = image(true);
    let record = record_at(&mut data, JOLIET_ROOT, 3);
    rename(record, &identifier("Su.txt;2", true));
    rename(
        record_at(&mut data, JOLIET_ROOT, 4),
        &identifier("su.txt;1", true),
    );
    let mut iso = open(&data);
    assert!(iso.lookup("su.txt").is_ok());
    assert!(iso.lookup("Su.txt").is_ok());
    let folding = Options {
        name_matching: NameMatching::AsciiInsensitive,
        ..Options::default()
    };
    let mut iso = Iso9660::open_with_options(data.as_slice(), folding).unwrap();
    assert_eq!(iso.lookup("su.txt").unwrap_err(), Error::AmbiguousName);
    assert!(iso.lookup("CAFé/要約.txt").is_ok());
    assert_eq!(iso.lookup("CAFÉ/要約.txt").unwrap_err(), Error::NotFound);

    rename(
        record_at(&mut data, JOLIET_ROOT, 3),
        &identifier("su.txt;2", true),
    );
    assert_eq!(
        open(&data).lookup("su.txt").unwrap_err(),
        Error::AmbiguousName
    );
    let mut iso = open(&data);
    let entries = iso.read_dir(&iso.root().clone()).unwrap();
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.name() == "su.txt")
            .count(),
        2
    );
}

#[test]
fn rejects_malformed_descriptor_fields_and_missing_terminator() {
    let baseline = image(true);
    assert!(Iso9660::open(baseline.as_slice()).is_ok());
    for (block, byte, value, message) in [
        (16, 1, 0, "invalid volume descriptor identifier"),
        (16, 6, 2, "invalid descriptor or file structure version"),
        (17, 881, 2, "invalid descriptor or file structure version"),
        (17, 7, 1, "nonzero reserved descriptor fields"),
        (16, 87, 99, "mismatched dual-endian field"),
        (16, 123, 99, "mismatched dual-endian field"),
        (16, 127, 99, "mismatched dual-endian field"),
        (16, 131, 99, "mismatched dual-endian field"),
        (17, 139, 99, "mismatched dual-endian field"),
        (16, 156, 0, "invalid directory record length or identifier"),
        (17, 189, 1, "invalid descriptor root record"),
        (18, 6, 2, "invalid descriptor type or version"),
        (18, 7, 1, "nonzero descriptor terminator padding"),
        (16, 0, 0, "missing primary descriptor"),
        (18, 0, 0, "missing volume descriptor terminator"),
    ] {
        let mut mutated = baseline.clone();
        sector(&mut mutated, block)[byte] = value;
        assert_eq!(
            open_error(&mutated),
            Error::InvalidFormat(message),
            "block {block}, byte {byte}"
        );
    }
    for (offset, value, error) in [
        (120, 2, Error::Unsupported("multiple volumes")),
        (124, 2, Error::Unsupported("multiple volumes")),
        (
            128,
            1024,
            Error::Unsupported("logical block size other than 2048"),
        ),
    ] {
        let mut data = baseline.clone();
        put_u16(&mut sector(&mut data, 16)[offset..offset + 4], value);
        assert_eq!(open_error(&data), error);
    }

    let mut data = baseline.clone();
    put_u32(&mut sector(&mut data, 17)[80..88], BLOCKS - 1);
    assert_eq!(
        open_error(&data),
        Error::InvalidFormat("descriptor volume sizes disagree")
    );
    assert_eq!(
        open_error(&baseline[..baseline.len() - 1]),
        Error::InvalidFormat("invalid declared volume length")
    );

    let mut data = baseline.clone();
    sector(&mut data, 16)[148..152].copy_from_slice(&BLOCKS.to_be_bytes());
    assert_eq!(
        open_error(&data),
        Error::InvalidFormat("extent outside the volume data area")
    );
    let mut data = baseline.clone();
    put_u32(&mut sector(&mut data, 17)[158..166], 18);
    assert_eq!(
        open_error(&data),
        Error::InvalidFormat("missing volume descriptor terminator")
    );
}

#[test]
fn detects_invalid_and_out_of_bounds_directory_records() {
    let baseline = image(true);
    assert!(open(&baseline).lookup("salut.txt").is_ok());

    let mut data = baseline.clone();
    record_at(&mut data, JOLIET_ROOT, 1)[33] = 0;
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("invalid directory self or parent record")
    );
    for (offset, value, error) in [
        (
            0,
            33,
            Error::InvalidFormat("invalid directory record length or identifier"),
        ),
        (1, 1, Error::Unsupported("extended attribute records")),
        (9, 1, Error::InvalidFormat("mismatched dual-endian field")),
        (25, 4, Error::Unsupported("associated files")),
        (26, 1, Error::Unsupported("interleaved file sections")),
        (27, 1, Error::Unsupported("interleaved file sections")),
    ] {
        let mut data = baseline.clone();
        record_at(&mut data, JOLIET_ROOT, 4)[offset] = value;
        assert_eq!(root_error(&data), error);
    }
    let mut data = baseline.clone();
    put_u16(&mut record_at(&mut data, JOLIET_ROOT, 4)[28..32], 2);
    assert_eq!(
        root_error(&data),
        Error::Unsupported("file sections on other volumes")
    );

    let mut data = baseline.clone();
    data.extend_from_slice(&[0; BLOCK]);
    put_u32(&mut record_at(&mut data, JOLIET_ROOT, 4)[2..10], BLOCKS);
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("extent outside the volume data area")
    );

    let mut data = baseline.clone();
    put_u32(&mut record_at(&mut data, JOLIET_ROOT, 4)[2..10], BLOCKS - 1);
    put_u32(
        &mut record_at(&mut data, JOLIET_ROOT, 4)[10..18],
        BLOCK as u32 + 1,
    );
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("extent outside the volume data area")
    );

    let mut data = baseline.clone();
    put_u32(&mut record_at(&mut data, JOLIET_ROOT, 4)[2..10], 16);
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("extent outside the volume data area")
    );

    let mut data = baseline.clone();
    let first_section = record_at(&mut data, JOLIET_ROOT, 5);
    first_section.fill(0);
    let next_sector = sector(&mut data, JOLIET_ROOT + 1);
    let (slots, _) = next_sector[..2032].as_chunks_mut::<254>();
    for slot in slots {
        write_record(slot, &identifier("T", true), 0, 0, 0);
        slot[0] = 254;
    }
    next_sector[2032] = 34;
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("directory record crosses a sector")
    );

    let mut data = baseline;
    sector(&mut data, JOLIET_ROOT)[BLOCK - 1] = 1;
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("nonzero directory sector padding")
    );
}

#[test]
fn rejects_incomplete_or_mismatched_multi_extent_chains() {
    let baseline = image(true);
    assert_eq!(
        open(&baseline).lookup("測定.bin").unwrap().extents().len(),
        2
    );

    let mut data = baseline.clone();
    sector(&mut data, JOLIET_ROOT + 1).fill(0);
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("unterminated multi-extent chain")
    );

    let mut data = baseline.clone();
    let last = record_at(&mut data, JOLIET_ROOT + 1, 0);
    let id_end = 33 + usize::from(last[32]);
    last[id_end - 1] = b'2';
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("interrupted multi-extent chain")
    );

    let mut data = baseline;
    record_at(&mut data, JOLIET_ROOT + 1, 0)[25] = 1;
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("interrupted multi-extent chain")
    );
}

#[test]
fn detects_directory_cycles_and_ancestor_overlap_from_all_directory_apis() {
    let baseline = image(true);
    assert!(open(&baseline).walk(|_, _| Ok(())).is_ok());

    let mut data = baseline.clone();
    let child = record_at(&mut data, JOLIET_ROOT, 2);
    put_u32(&mut child[2..10], (JOLIET_ROOT + 1) as u32);
    let error = Error::InvalidFormat("directory cycle or overlapping ancestor");
    assert_eq!(root_error(&data), error);

    let mut data = baseline;
    let nested = record_at(&mut data, JOLIET_CHILD, 2);
    rename(nested, &identifier("Loop", true));
    put_u32(&mut nested[2..10], JOLIET_ROOT as u32);
    put_u32(&mut nested[10..18], 2 * BLOCK as u32);
    nested[25] = 2;
    let mut iso = open(&data);
    let child = iso.lookup("Café").unwrap();
    assert_eq!(iso.read_dir(&child).unwrap_err(), error);
    assert_eq!(iso.lookup("Café/Loop").unwrap_err(), error);
    assert_eq!(iso.walk(|_, _| Ok(())), Err(error));
}

#[test]
fn rejected_names_leave_siblings_visible_to_listing_lookup_and_walk() {
    let long_name = "a".repeat(103);
    let mut data = image(true);
    let record = record_at(&mut data, JOLIET_ROOT, 3);
    rename(record, &identifier("aux.c;1", true));
    let tail = sector(&mut data, JOLIET_ROOT + 1);
    let end = usize::from(tail[0]);
    write_record(&mut tail[end..], &identifier(&long_name, true), 32, 0, 0);

    let mut iso = open(&data);
    let listing = iso.read_dir(&iso.root().clone()).unwrap();
    assert_eq!(
        listing.iter().map(|entry| entry.name()).collect::<Vec<_>>(),
        ["Café", "salut.txt", "測定.bin", long_name.as_str()]
    );
    assert_eq!(iso.lookup("aux.c").unwrap_err(), Error::InvalidPath);
    assert_eq!(iso.lookup(&long_name).unwrap().name(), long_name);
    assert!(iso.lookup("Café/要約.txt").is_ok());
    let mut walked = Vec::new();
    iso.walk(|path, _| {
        walked.push(path.to_owned());
        Ok(())
    })
    .unwrap();
    assert!(walked.iter().any(|path| path == "Café/要約.txt"));
    assert!(walked.contains(&long_name));
    assert!(!walked.iter().any(|path| path == "aux.c"));
}

#[test]
fn lists_and_finds_full_width_joliet_names_with_multibyte_characters() {
    // 103 UCS-2 code units fill a long Joliet identifier but take 309 UTF-8 bytes.
    let long_name = "測".repeat(103);
    let mut data = image(true);
    let tail = sector(&mut data, JOLIET_ROOT + 1);
    let end = usize::from(tail[0]);
    write_record(&mut tail[end..], &identifier(&long_name, true), 32, 0, 0);

    let mut iso = open(&data);
    let listing = iso.read_dir(&iso.root().clone()).unwrap();
    assert_eq!(listing.last().unwrap().name(), long_name);
    assert_eq!(iso.lookup(&long_name).unwrap().name(), long_name);
    assert_eq!(
        iso.lookup(&"a".repeat(256)).unwrap_err(),
        Error::InvalidPath
    );
}

#[test]
fn reads_versionless_primary_file_with_a_trailing_dot() {
    let mut data = image(false);
    rename(record_at(&mut data, PRIMARY_ROOT, 3), b"README.");
    assert_eq!(open(&data).lookup("README").unwrap().name(), "README");
}

#[test]
fn rejected_multi_extent_name_still_requires_a_complete_chain() {
    let mut data = image(true);
    let raw = identifier("con.h;1", true);
    rename(record_at(&mut data, JOLIET_ROOT, 5), &raw);
    rename(record_at(&mut data, JOLIET_ROOT + 1, 0), &raw);
    let mut iso = open(&data);
    let listing = iso.read_dir(&iso.root().clone()).unwrap();
    assert_eq!(
        listing.iter().map(|entry| entry.name()).collect::<Vec<_>>(),
        ["Café", "EMPTY", "salut.txt"]
    );

    let limits = Limits {
        max_extents: 1,
        ..Limits::default()
    };
    let mut iso = Iso9660::open_with_options(data.as_slice(), options(limits)).unwrap();
    assert_eq!(
        iso.read_dir(&iso.root().clone()).unwrap_err(),
        Error::LimitExceeded(Limit::Extents)
    );

    sector(&mut data, JOLIET_ROOT + 1).fill(0);
    assert_eq!(
        root_error(&data),
        Error::InvalidFormat("unterminated multi-extent chain")
    );
}

#[test]
fn rejects_hostile_names_and_requires_opt_in_for_supplementary_code_points() {
    let baseline = image(true);
    let invalid = Error::InvalidFormat("invalid file or directory identifier");
    let mut iso = open(&baseline);
    for path in [
        "..",
        "missing/../x",
        "Café/..",
        "./salut.txt",
        "Café//x",
        "Café/",
        "//salut.txt",
        "Café\\x",
        "NUL.txt",
        "x\0y",
    ] {
        assert_eq!(
            iso.lookup(path).unwrap_err(),
            Error::InvalidPath,
            "{path:?}"
        );
    }
    for name in [
        "..",
        "..;1",
        "a/b",
        "a\\b",
        "x\0y",
        "C:x",
        "NUL.txt",
        "COM¹",
        "trailing.",
        "aux.c;1",
        "con.h;1",
        "a|b.txt;1",
        "a\"b;1",
        "<x>.txt;1",
        "notes ;1",
    ] {
        let mut data = baseline.clone();
        rename(
            record_at(&mut data, JOLIET_ROOT, 4),
            &identifier(name, true),
        );
        let mut iso = open(&data);
        let listing = iso.read_dir(&iso.root().clone()).unwrap();
        assert_eq!(
            listing.iter().map(|entry| entry.name()).collect::<Vec<_>>(),
            ["Café", "EMPTY", "測定.bin"],
            "{name:?}",
        );
    }

    for raw in [
        &[0xd8, 0x00][..],
        &[0xdc, 0x00],
        &[0xd8, 0x00, 0x00, b'a'],
        &[0, b'A', 0],
    ] {
        let mut data = baseline.clone();
        rename(record_at(&mut data, JOLIET_ROOT, 4), raw);
        assert_eq!(root_error(&data), invalid);
        let utf16 = Options {
            joliet_encoding: JolietEncoding::Utf16,
            ..Options::default()
        };
        let mut iso = Iso9660::open_with_options(data.as_slice(), utf16).unwrap();
        assert_eq!(iso.read_dir(&iso.root().clone()).unwrap_err(), invalid);
    }
    let mut data = baseline;
    rename(
        record_at(&mut data, JOLIET_ROOT, 4),
        &identifier("🪁.txt;1", true),
    );
    assert_eq!(root_error(&data), invalid);
    let utf16 = Options {
        joliet_encoding: JolietEncoding::Utf16,
        ..Options::default()
    };
    let mut iso = Iso9660::open_with_options(data.as_slice(), utf16).unwrap();
    assert!(iso.lookup("🪁.txt").is_ok());

    let mut data = image(false);
    rename(record_at(&mut data, PRIMARY_ROOT, 4), b"..;1");
    assert_eq!(
        open(&data).lookup("INTRO.TXT").unwrap_err(),
        Error::NotFound
    );
    assert!(open(&data).lookup("REPORT.BIN").is_ok());
}

#[test]
fn enforces_each_budget_on_valid_input() {
    let data = image(true);
    let limits = Limits {
        max_descriptors: 2,
        ..Limits::default()
    };
    assert_eq!(
        Iso9660::open_with_options(data.as_slice(), options(limits)).err(),
        Some(Error::LimitExceeded(Limit::Descriptors))
    );
    let exact = Limits {
        max_descriptors: 3,
        ..limits
    };
    assert!(Iso9660::open_with_options(data.as_slice(), options(exact)).is_ok());

    for (limits, limit) in [
        (
            Limits {
                max_directory_bytes: 2 * BLOCK as u64 - 1,
                ..Limits::default()
            },
            Limit::DirectoryBytes,
        ),
        (
            Limits {
                max_directory_work: 2 * BLOCK as u64,
                ..Limits::default()
            },
            Limit::DirectoryWork,
        ),
        (
            Limits {
                max_records: 7,
                ..Limits::default()
            },
            Limit::Records,
        ),
        (
            Limits {
                max_depth: 0,
                ..Limits::default()
            },
            Limit::Depth,
        ),
        (
            Limits {
                max_extents: 1,
                ..Limits::default()
            },
            Limit::Extents,
        ),
    ] {
        let mut iso = Iso9660::open_with_options(data.as_slice(), options(limits)).unwrap();
        assert_eq!(iso.walk(|_, _| Ok(())), Err(Error::LimitExceeded(limit)));
    }

    let limits = Limits {
        max_directory_work: 2 * BLOCK as u64,
        ..Limits::default()
    };
    let mut iso = Iso9660::open_with_options(data.as_slice(), options(limits)).unwrap();
    assert!(iso.lookup("salut.txt").is_ok());
    assert_eq!(
        iso.lookup("Café/要約.txt").unwrap_err(),
        Error::LimitExceeded(Limit::DirectoryWork)
    );

    let limits = Limits {
        max_whole_file_bytes: 1,
        ..Limits::default()
    };
    let mut iso = Iso9660::open_with_options(data.as_slice(), options(limits)).unwrap();
    let file = iso.lookup("salut.txt").unwrap();
    assert_eq!(
        iso.read_file(&file),
        Err(Error::LimitExceeded(Limit::WholeFileBytes))
    );
    let mut buffer = [0; 5];
    assert_eq!(iso.read_range_into(&file, 0, &mut buffer), Ok(5));
    assert_eq!(&buffer, b"Hello");
}

#[test]
fn walk_charges_each_visit_to_an_empty_directory_even_at_the_same_extent() {
    let mut data = image(true);
    let empty_dir = sector(&mut data, JOLIET_CHILD);
    empty_dir[68..].fill(0);
    let alias = record_at(&mut data, JOLIET_ROOT, 3);
    put_u32(&mut alias[2..10], JOLIET_CHILD as u32);
    put_u32(&mut alias[10..18], BLOCK as u32);
    alias[25] = 2;
    rename(alias, &identifier("Empty", true));

    let limits = Limits {
        max_directory_work: 3 * BLOCK as u64,
        ..Limits::default()
    };
    let mut iso = Iso9660::open_with_options(data.as_slice(), options(limits)).unwrap();
    let mut visited = Vec::new();
    assert_eq!(
        iso.walk(|path, _| {
            visited.push(path.to_owned());
            Ok(())
        }),
        Err(Error::LimitExceeded(Limit::DirectoryWork))
    );
    assert_eq!(visited, ["Café", "Empty"]);

    let limits = Limits {
        max_directory_work: 4 * BLOCK as u64,
        ..limits
    };
    let mut iso = Iso9660::open_with_options(data.as_slice(), options(limits)).unwrap();
    assert!(iso.walk(|_, _| Ok(())).is_ok());
}

struct BoundedSource<'a> {
    image: &'a [u8],
    chunk: usize,
    fault: Option<(u64, IoError)>,
}

impl ReadAt for BoundedSource<'_> {
    fn image_len(&mut self) -> Result<u64, IoError> {
        Ok(self.image.len() as u64)
    }

    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, IoError> {
        assert!(out.len() <= 16 * 1024);
        if let Some((at, error)) = self.fault
            && offset >= at
        {
            return match error {
                IoError::UnexpectedEof => Ok(0),
                IoError::InvalidReadCount => Ok(out.len() + 1),
                _ => Err(error),
            };
        }
        let length = out.len().min(self.chunk);
        self.image.read_at(offset, &mut out[..length])
    }
}

#[test]
fn reads_partial_sources_in_bounded_chunks_and_propagates_io_faults() {
    let mut data = image(false);
    data.resize(48 * BLOCK, 0);
    put_u32(&mut sector(&mut data, 16)[80..88], 48);
    let intro = record_at(&mut data, PRIMARY_ROOT, 4);
    put_u32(&mut intro[2..10], 36);
    put_u32(&mut intro[10..18], 20_000);
    data[36 * BLOCK..36 * BLOCK + 20_000].fill(b'X');

    for chunk in [7, usize::MAX] {
        let source = BoundedSource {
            image: &data,
            chunk,
            fault: None,
        };
        let mut iso = Iso9660::open(source).unwrap();
        let file = iso.lookup("INTRO.TXT").unwrap();
        assert_eq!(iso.read_file(&file).unwrap(), vec![b'X'; 20_000]);
    }

    for fault in [
        IoError::UnexpectedEof,
        IoError::InvalidReadCount,
        IoError::Read,
        IoError::Seek,
    ] {
        let source = BoundedSource {
            image: &data,
            chunk: 7,
            fault: Some((36 * BLOCK as u64 + 7, fault)),
        };
        let mut iso = Iso9660::open(source).unwrap();
        let file = iso.lookup("INTRO.TXT").unwrap();
        let mut out = [0; 12];
        assert_eq!(
            iso.read_range_into(&file, 0, &mut out),
            Err(Error::Io(fault))
        );
        assert_eq!(&out[..7], b"XXXXXXX");
    }
}

#[cfg(feature = "std")]
#[test]
fn seek_adapter_reads_images_and_maps_seek_failures() {
    use iso9660_joliet::SeekReader;
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    let mut iso = Iso9660::open(SeekReader::new(Cursor::new(image(true)))).unwrap();
    let file = iso.lookup("salut.txt").unwrap();
    assert_eq!(
        iso.read_file(&file).unwrap(),
        b"Hello from a synthetic image.\n"
    );

    struct NoSeek;
    impl Seek for NoSeek {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    impl Read for NoSeek {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
    }
    assert_eq!(
        Iso9660::open(SeekReader::new(NoSeek)).err(),
        Some(Error::Io(IoError::Seek))
    );
}

fn next(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state
}

#[test]
fn seeded_hostile_image_mutations_never_panic() {
    let mut random = 0x7db8_f157;
    let blocks = [
        16,
        17,
        18,
        PRIMARY_ROOT,
        JOLIET_ROOT,
        JOLIET_ROOT + 1,
        JOLIET_CHILD,
    ];
    let baseline = image(true);
    let mut descriptor_failures = 0;
    let mut directory_failures = 0;
    let mut successful_walks = 0;
    for iteration in 0..1024 {
        let mut data = baseline.clone();
        let block = blocks[iteration % blocks.len()];
        let record_area = if block == JOLIET_ROOT { 320 } else { 192 };
        for _ in 0..=iteration % 4 {
            let index = next(&mut random) as usize % record_area;
            sector(&mut data, block)[index] ^= (next(&mut random) as u8) | 1;
        }
        if iteration % 17 == 0 {
            data.truncate(next(&mut random) as usize % baseline.len());
        }

        let result = std::panic::catch_unwind(|| match Iso9660::open(data.as_slice()) {
            Ok(mut iso) => {
                iso.walk(|_, _| Ok(()))?;
                if let Ok(file) = iso.lookup("測定.bin") {
                    for offset in [0, BLOCK as u64 - 2, file.size(), u64::MAX] {
                        iso.read_range_into(&file, offset, &mut [0; 8])?;
                    }
                }
                Ok::<_, Error>(true)
            }
            Err(_) => Ok(false),
        });
        match result.unwrap_or_else(|_| panic!("parser panicked after mutation {iteration}")) {
            Ok(true) => successful_walks += 1,
            Ok(false) => descriptor_failures += 1,
            Err(_) => directory_failures += 1,
        }
    }
    assert!(descriptor_failures > 0);
    assert!(directory_failures > 0);
    assert!(successful_walks > 0);
}
