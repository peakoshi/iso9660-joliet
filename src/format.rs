use crate::{Error, JolietEncoding, Limit, Namespace, ReadAt, Selection, source::read_exact};

pub(crate) const BLOCK: usize = 2048;
const FIRST_DESCRIPTOR: u64 = 16 * BLOCK as u64;
const DIRECTORY: u8 = 0x02;
const MORE_SECTIONS: u8 = 0x80;

/// A checked, contiguous file or directory section.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Extent {
    block: u32,
    length: u32,
}

impl Extent {
    /// Start of the section in 2048-byte logical blocks.
    pub fn logical_block(self) -> u32 {
        self.block
    }

    /// Number of data bytes in this section.
    pub fn byte_len(self) -> u32 {
        self.length
    }

    /// Start of the section in bytes from the beginning of the image.
    pub fn byte_offset(self) -> u64 {
        u64::from(self.block) * BLOCK as u64
    }

    fn end(self) -> u64 {
        self.byte_offset() + u64::from(self.length)
    }

    pub(crate) fn overlaps(self, other: Self) -> bool {
        self.byte_offset() < other.end() && other.byte_offset() < self.end()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Bounds {
    pub(crate) data_start: u64,
    end: u64,
}

impl Bounds {
    fn check(self, extent: Extent) -> Result<(), Error> {
        if extent.end() > self.end || (extent.length != 0 && extent.byte_offset() < self.data_start)
        {
            return Err(Error::InvalidFormat("extent outside the volume data area"));
        }
        Ok(())
    }
}

pub(crate) struct Record<'a> {
    pub(crate) id: &'a [u8],
    pub(crate) extent: Extent,
    flags: u8,
}

impl Record<'_> {
    pub(crate) fn directory(&self) -> bool {
        self.flags & DIRECTORY != 0
    }

    pub(crate) fn continues(&self) -> bool {
        self.flags & MORE_SECTIONS != 0
    }

    pub(crate) fn attributes(&self) -> u8 {
        self.flags & !MORE_SECTIONS
    }
}

pub(crate) fn record(bytes: &[u8], bounds: Bounds) -> Result<Record<'_>, Error> {
    const MALFORMED: Error = Error::InvalidFormat("invalid directory record length or identifier");
    if bytes.len() < 34 || !bytes.len().is_multiple_of(2) || usize::from(bytes[0]) != bytes.len() {
        return Err(MALFORMED);
    }
    let id_len = usize::from(bytes[32]);
    let id_end = 33 + id_len;
    let id = bytes
        .get(33..id_end)
        .filter(|id| !id.is_empty())
        .ok_or(MALFORMED)?;
    if id_len.is_multiple_of(2) && bytes.get(id_end) != Some(&0) {
        return Err(MALFORMED);
    }

    let extent = Extent {
        block: dual_u32(&bytes[2..10])?,
        length: dual_u32(&bytes[10..18])?,
    };
    let flags = bytes[25];
    if bytes[1] != 0 {
        return Err(Error::Unsupported("extended attribute records"));
    }
    if bytes[26] != 0 || bytes[27] != 0 {
        return Err(Error::Unsupported("interleaved file sections"));
    }
    if dual_u16(&bytes[28..32])? != 1 {
        return Err(Error::Unsupported("file sections on other volumes"));
    }
    if flags & 0x78 != 0 {
        return Err(Error::InvalidFormat("invalid directory record flags"));
    }
    if flags & 0x04 != 0 {
        return Err(Error::Unsupported("associated files"));
    }
    if flags & DIRECTORY != 0
        && (flags & MORE_SECTIONS != 0
            || extent.length == 0
            || !extent.length.is_multiple_of(BLOCK as u32))
    {
        return Err(Error::InvalidFormat("invalid directory extent"));
    }
    bounds.check(extent)?;
    Ok(Record { id, extent, flags })
}

pub(crate) struct Volume {
    pub(crate) bounds: Bounds,
    pub(crate) root: Extent,
    pub(crate) namespace: Namespace,
}

#[derive(Clone, Copy)]
struct Hierarchy {
    root: Extent,
    first_data: u64,
    end: u64,
}

pub(crate) fn volume(
    source: &mut impl ReadAt,
    selection: Selection,
    encoding: JolietEncoding,
    max_descriptors: u32,
) -> Result<Volume, Error> {
    let image_len = source.image_len().map_err(Error::Io)?;
    let mut descriptor = [0; BLOCK];
    let mut primary: Option<(Hierarchy, [u8; BLOCK])> = None;
    let mut joliet: Option<(Hierarchy, u8)> = None;
    let mut volume_end = None;
    let mut first_data = image_len;

    for index in 0..max_descriptors {
        let offset = FIRST_DESCRIPTOR + u64::from(index) * BLOCK as u64;
        let next_sector = offset + BLOCK as u64;
        if next_sector > volume_end.unwrap_or(image_len) || next_sector > first_data {
            return Err(Error::InvalidFormat("missing volume descriptor terminator"));
        }
        read_exact(source, offset, &mut descriptor)?;
        if &descriptor[1..6] != b"CD001" {
            return Err(Error::InvalidFormat("invalid volume descriptor identifier"));
        }

        let version = descriptor[6];
        let kind = descriptor[0];
        match kind {
            0 | 3 if version == 1 => {}
            1 => {
                let hierarchy = hierarchy(&descriptor, image_len, false)?;
                check_geometry(&mut volume_end, hierarchy.end)?;
                first_data = first_data.min(hierarchy.first_data);
                if let Some((_, original)) = &primary {
                    if original != &descriptor {
                        return Err(Error::InvalidFormat("conflicting primary descriptors"));
                    }
                } else {
                    primary = Some((hierarchy, descriptor));
                }
            }
            2 => {
                let level = match &descriptor[88..91] {
                    b"%/@" => 1,
                    b"%/C" => 2,
                    b"%/E" => 3,
                    _ if matches!(version, 1 | 2) => continue,
                    _ => return Err(Error::InvalidFormat("invalid descriptor version")),
                };
                let hierarchy = hierarchy(&descriptor, image_len, true)?;
                check_geometry(&mut volume_end, hierarchy.end)?;
                first_data = first_data.min(hierarchy.first_data);
                if joliet.is_none_or(|(_, previous)| level > previous) {
                    joliet = Some((hierarchy, level));
                }
            }
            255 if version == 1 => {
                if descriptor[7..].iter().any(|&byte| byte != 0) {
                    return Err(Error::InvalidFormat(
                        "nonzero descriptor terminator padding",
                    ));
                }
                let (primary, _) =
                    primary.ok_or(Error::InvalidFormat("missing primary descriptor"))?;
                let (chosen, namespace) = match (selection, joliet) {
                    (Selection::Primary, _) | (Selection::PreferJoliet, None) => {
                        (primary, Namespace::Primary)
                    }
                    (_, Some((chosen, level))) => (chosen, Namespace::Joliet { level, encoding }),
                    (Selection::RequireJoliet, None) => {
                        return Err(Error::Unsupported("image has no Joliet hierarchy"));
                    }
                };
                return Ok(Volume {
                    bounds: Bounds {
                        data_start: next_sector,
                        end: chosen.end,
                    },
                    root: chosen.root,
                    namespace,
                });
            }
            _ => return Err(Error::InvalidFormat("invalid descriptor type or version")),
        }
    }
    Err(Error::LimitExceeded(Limit::Descriptors))
}

fn check_geometry(previous_end: &mut Option<u64>, end: u64) -> Result<(), Error> {
    if previous_end.is_some_and(|previous| previous != end) {
        return Err(Error::InvalidFormat("descriptor volume sizes disagree"));
    }
    *previous_end = Some(end);
    Ok(())
}

fn hierarchy(bytes: &[u8; BLOCK], image_len: u64, joliet: bool) -> Result<Hierarchy, Error> {
    if bytes[6] != 1 || bytes[881] != 1 {
        return Err(Error::InvalidFormat(
            "invalid descriptor or file structure version",
        ));
    }
    let reserved = if joliet { 91..120 } else { 88..120 };
    if bytes[7] != 0
        || bytes[72..80].iter().any(|&byte| byte != 0)
        || bytes[reserved].iter().any(|&byte| byte != 0)
        || bytes[882] != 0
        || bytes[1395..].iter().any(|&byte| byte != 0)
    {
        return Err(Error::InvalidFormat("nonzero reserved descriptor fields"));
    }
    let end = u64::from(dual_u32(&bytes[80..88])?) * BLOCK as u64;
    let set_size = dual_u16(&bytes[120..124])?;
    let sequence = dual_u16(&bytes[124..128])?;
    if set_size != 1 || sequence != 1 {
        return Err(Error::Unsupported("multiple volumes"));
    }
    if usize::from(dual_u16(&bytes[128..132])?) != BLOCK {
        return Err(Error::Unsupported("logical block size other than 2048"));
    }
    if end > image_len || end < FIRST_DESCRIPTOR + 2 * BLOCK as u64 {
        return Err(Error::InvalidFormat("invalid declared volume length"));
    }
    let bounds = Bounds {
        data_start: FIRST_DESCRIPTOR + 2 * BLOCK as u64,
        end,
    };
    let root = record(&bytes[156..190], bounds)?;
    if root.id != [0] || !root.directory() {
        return Err(Error::InvalidFormat("invalid descriptor root record"));
    }

    let table_size = dual_u32(&bytes[132..140])?;
    if table_size < 10 || !table_size.is_multiple_of(2) {
        return Err(Error::InvalidFormat("invalid path table size"));
    }
    let mut first_data = root.extent.byte_offset();
    let (locations, _) = bytes[140..156].as_chunks();
    for (index, &location) in locations.iter().enumerate() {
        let block = if index < 2 {
            u32::from_le_bytes(location)
        } else {
            u32::from_be_bytes(location)
        };
        if block == 0 && index % 2 != 0 {
            continue;
        }
        let table = Extent {
            block,
            length: table_size,
        };
        bounds.check(table)?;
        first_data = first_data.min(table.byte_offset());
    }
    Ok(Hierarchy {
        root: root.extent,
        first_data,
        end,
    })
}

fn dual_u16(bytes: &[u8]) -> Result<u16, Error> {
    let le = u16::from_le_bytes(array(&bytes[..2]));
    let be = u16::from_be_bytes(array(&bytes[2..]));
    same_value(le, be)
}

fn dual_u32(bytes: &[u8]) -> Result<u32, Error> {
    let le = u32::from_le_bytes(array(&bytes[..4]));
    let be = u32::from_be_bytes(array(&bytes[4..]));
    same_value(le, be)
}

fn array<const N: usize>(bytes: &[u8]) -> [u8; N] {
    let mut value = [0; N];
    value.copy_from_slice(bytes);
    value
}

fn same_value<T: Copy + Eq>(le: T, be: T) -> Result<T, Error> {
    if le != be {
        return Err(Error::InvalidFormat("mismatched dual-endian field"));
    }
    Ok(le)
}
