pub const BLOCK: usize = 2048;
pub const BLOCKS: u32 = 36;
pub const PRIMARY_ROOT: usize = 23;
pub const PRIMARY_CHILD: usize = 24;
pub const JOLIET_ROOT: usize = 25;
pub const JOLIET_CHILD: usize = 27;
pub const FIRST_SECTION: &[u8; BLOCK] = &[b'~'; BLOCK];
pub const LAST_SECTION: &[u8] = b"wrap\n";
const SHARED_TEXT: &[u8] = b"Hello from a synthetic image.\n";
const NESTED_TEXT: &[u8] = b"A line from the archive.\n";

pub fn image(joliet: bool) -> Vec<u8> {
    let mut bytes = vec![0; BLOCKS as usize * BLOCK];
    write_hierarchy(&mut bytes, false);
    if joliet {
        write_hierarchy(&mut bytes, true);
    }
    let end = if joliet { 18 } else { 17 };
    let terminator = sector(&mut bytes, end);
    terminator[..7].copy_from_slice(b"\xffCD001\x01");

    for (block, data) in [
        (28, SHARED_TEXT),
        (29, FIRST_SECTION.as_slice()),
        (31, LAST_SECTION),
        (32, NESTED_TEXT),
    ] {
        sector(&mut bytes, block)[..data.len()].copy_from_slice(data);
    }
    bytes
}

fn write_hierarchy(bytes: &mut [u8], joliet: bool) {
    let (descriptor, table, root, child, root_len, dir, text, report, nested) = if joliet {
        (
            17,
            21,
            JOLIET_ROOT,
            JOLIET_CHILD,
            2 * BLOCK,
            "Café",
            "salut.txt;1",
            "測定.bin;1",
            "要約.txt;1",
        )
    } else {
        (
            16,
            19,
            PRIMARY_ROOT,
            PRIMARY_CHILD,
            BLOCK,
            "ARCHIVE",
            "INTRO.TXT;1",
            "REPORT.BIN;1",
            "NOTES.TXT;1",
        )
    };
    let directory_name = identifier(dir, joliet);
    let mut table_size = 0;
    for big in [false, true] {
        let path_table = sector(bytes, table + usize::from(big));
        table_size = write_path(path_table, &[0], root, 1, big);
        table_size += write_path(
            &mut path_table[table_size..],
            &directory_name,
            child,
            1,
            big,
        );
    }

    let volume = sector(bytes, descriptor);
    volume[0] = if joliet { 2 } else { 1 };
    volume[1..7].copy_from_slice(b"CD001\x01");
    for field in [8..40, 40..72, 190..318, 318..446, 446..574, 574..702] {
        if joliet {
            let (units, _) = volume[field].as_chunks_mut();
            for unit in units {
                *unit = *b"\0 ";
            }
        } else {
            volume[field].fill(b' ');
        }
    }
    for field in [702..739, 739..776, 776..813] {
        volume[field].fill(b' ');
    }
    for field in [813..829, 830..846, 847..863, 864..880] {
        volume[field].fill(b'0');
    }
    if joliet {
        volume[40..48].copy_from_slice(b"\0D\0E\0M\0O");
        volume[88..91].copy_from_slice(b"%/E");
    } else {
        volume[40..44].copy_from_slice(b"DEMO");
    }
    put_u32(&mut volume[80..88], BLOCKS);
    for (offset, value) in [(120, 1), (124, 1), (128, BLOCK as u16)] {
        put_u16(&mut volume[offset..offset + 4], value);
    }
    put_u32(&mut volume[132..140], table_size as u32);
    volume[140..144].copy_from_slice(&(table as u32).to_le_bytes());
    volume[148..152].copy_from_slice(&((table + 1) as u32).to_be_bytes());
    write_record(&mut volume[156..190], &[0], root, root_len, 2);
    volume[881] = 1;

    let mut listing = sector(bytes, root);
    append(&mut listing, &[0], root, root_len, 2);
    append(&mut listing, &[1], root, root_len, 2);
    append(&mut listing, &directory_name, child, BLOCK, 2);
    append(&mut listing, &identifier("EMPTY.;1", joliet), 0, 0, 0);
    append(
        &mut listing,
        &identifier(text, joliet),
        28,
        SHARED_TEXT.len(),
        0,
    );
    append(
        &mut listing,
        &identifier(report, joliet),
        29,
        FIRST_SECTION.len(),
        0x80,
    );
    if joliet {
        listing = sector(bytes, root + 1);
    }
    append(
        &mut listing,
        &identifier(report, joliet),
        31,
        LAST_SECTION.len(),
        0,
    );

    let mut listing = sector(bytes, child);
    append(&mut listing, &[0], child, BLOCK, 2);
    append(&mut listing, &[1], root, root_len, 2);
    append(
        &mut listing,
        &identifier(nested, joliet),
        32,
        NESTED_TEXT.len(),
        0,
    );
}

pub fn identifier(name: &str, joliet: bool) -> Vec<u8> {
    if joliet {
        name.encode_utf16().flat_map(u16::to_be_bytes).collect()
    } else {
        name.as_bytes().to_vec()
    }
}

pub fn sector(image: &mut [u8], block: usize) -> &mut [u8] {
    &mut image[block * BLOCK..(block + 1) * BLOCK]
}

pub fn put_u16(out: &mut [u8], value: u16) {
    out[..2].copy_from_slice(&value.to_le_bytes());
    out[2..].copy_from_slice(&value.to_be_bytes());
}

pub fn put_u32(out: &mut [u8], value: u32) {
    out[..4].copy_from_slice(&value.to_le_bytes());
    out[4..].copy_from_slice(&value.to_be_bytes());
}

pub fn write_record(out: &mut [u8], id: &[u8], block: usize, size: usize, flags: u8) -> usize {
    let length = (33 + id.len()).next_multiple_of(2);
    let bytes = &mut out[..length];
    bytes.fill(0);
    bytes[0] = length as u8;
    put_u32(&mut bytes[2..10], block as u32);
    put_u32(&mut bytes[10..18], size as u32);
    bytes[25] = flags;
    put_u16(&mut bytes[28..32], 1);
    bytes[32] = id.len() as u8;
    bytes[33..33 + id.len()].copy_from_slice(id);
    length
}

fn append(out: &mut &mut [u8], id: &[u8], block: usize, size: usize, flags: u8) {
    let size = write_record(out, id, block, size, flags);
    *out = &mut core::mem::take(out)[size..];
}

fn write_path(out: &mut [u8], id: &[u8], block: usize, parent: u16, big: bool) -> usize {
    let block = block as u32;
    let extent = if big {
        block.to_be_bytes()
    } else {
        block.to_le_bytes()
    };
    let parent = if big {
        parent.to_be_bytes()
    } else {
        parent.to_le_bytes()
    };
    out[0] = id.len() as u8;
    out[2..6].copy_from_slice(&extent);
    out[6..8].copy_from_slice(&parent);
    out[8..8 + id.len()].copy_from_slice(id);
    (8 + id.len()).next_multiple_of(2)
}
