use alloc::{rc::Rc, vec::Vec};

use crate::{
    Entry, EntryKind, Error, Extent, Limit, Limits, ReadAt,
    format::{BLOCK, Record, Volume, record},
    name,
    source::read_exact,
};

pub(crate) struct Ancestor {
    extent: Extent,
    parent: Option<Rc<Self>>,
    depth: usize,
}

impl Ancestor {
    fn check_child(&self, child: Extent, limits: Limits) -> Result<(), Error> {
        let mut current = Some(self);
        while let Some(ancestor) = current {
            if ancestor.extent.overlaps(child) {
                return Err(Error::InvalidFormat(
                    "directory cycle or overlapping ancestor",
                ));
            }
            current = ancestor.parent.as_deref();
        }
        if self.depth >= limits.max_depth {
            return Err(Error::LimitExceeded(Limit::Depth));
        }
        Ok(())
    }
}

pub(crate) struct Budget {
    bytes: u64,
    records: usize,
}

impl Budget {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            bytes: limits.max_directory_work,
            records: limits.max_records,
        }
    }

    fn charge_directory(&mut self, bytes: u64, limits: Limits) -> Result<(), Error> {
        if bytes > limits.max_directory_bytes {
            return Err(Error::LimitExceeded(Limit::DirectoryBytes));
        }
        self.bytes = self
            .bytes
            .checked_sub(bytes)
            .ok_or(Error::LimitExceeded(Limit::DirectoryWork))?;
        Ok(())
    }

    fn charge_record(&mut self) -> Result<(), Error> {
        self.records = self
            .records
            .checked_sub(1)
            .ok_or(Error::LimitExceeded(Limit::Records))?;
        Ok(())
    }
}

struct Pending {
    identifier: Vec<u8>,
    flags: u8,
    size: u64,
    extents: Vec<Extent>,
}

impl Pending {
    fn append(&mut self, record: &Record<'_>, limits: Limits) -> Result<(), Error> {
        if self.identifier != record.id || self.flags != record.attributes() {
            return Err(Error::InvalidFormat("interrupted multi-extent chain"));
        }
        self.size = self
            .size
            .checked_add(u64::from(record.extent.byte_len()))
            .ok_or(Error::InvalidFormat("multi-extent length overflow"))?;
        push_file_extent(&mut self.extents, record.extent, limits)
    }
}

pub(crate) fn read(
    source: &mut impl ReadAt,
    volume: &Volume,
    directory: &Entry,
    limits: Limits,
    budget: &mut Budget,
) -> Result<Vec<Entry>, Error> {
    let extent = directory.extents[0];
    budget.charge_directory(directory.size, limits)?;

    let parent = directory.parent.as_deref();
    let parent_extent = parent.map_or(extent, |ancestor| ancestor.extent);
    let ancestor = Rc::new(Ancestor {
        extent,
        depth: parent.map_or(0, |ancestor| ancestor.depth + 1),
        parent: directory.parent.clone(),
    });

    let mut entries = Vec::new();
    let mut pending: Option<Pending> = None;
    let mut special_records = 0;
    let mut sector = [0; BLOCK];
    for position in (0..directory.size).step_by(BLOCK) {
        read_exact(source, extent.byte_offset() + position, &mut sector)?;
        let mut rest = sector.as_slice();
        while let Some((&length, _)) = rest.split_first() {
            if length == 0 {
                if rest.iter().any(|&byte| byte != 0) {
                    return Err(Error::InvalidFormat("nonzero directory sector padding"));
                }
                break;
            }
            budget.charge_record()?;
            let (bytes, next) = rest
                .split_at_checked(usize::from(length))
                .ok_or(Error::InvalidFormat("directory record crosses a sector"))?;
            rest = next;
            let record = record(bytes, volume.bounds)?;

            if special_records < 2 {
                let link = if special_records == 0 {
                    extent
                } else {
                    parent_extent
                };
                if !record.directory() || record.id != [special_records] || record.extent != link {
                    return Err(Error::InvalidFormat(
                        "invalid directory self or parent record",
                    ));
                }
                special_records += 1;
                continue;
            }
            if matches!(record.id, [0] | [1]) {
                return Err(Error::InvalidFormat(
                    "misplaced reserved directory identifier",
                ));
            }

            let (kind, parent, size, extents) = if let Some(mut chain) = pending.take() {
                chain.append(&record, limits)?;
                if record.continues() {
                    pending = Some(chain);
                    continue;
                }
                (EntryKind::File, None, chain.size, chain.extents)
            } else if record.directory() {
                ancestor.check_child(record.extent, limits)?;
                (
                    EntryKind::Directory,
                    Some(Rc::clone(&ancestor)),
                    u64::from(record.extent.byte_len()),
                    alloc::vec![record.extent],
                )
            } else {
                let size = u64::from(record.extent.byte_len());
                let mut extents = Vec::new();
                push_file_extent(&mut extents, record.extent, limits)?;
                if record.continues() {
                    pending = Some(Pending {
                        identifier: record.id.to_vec(),
                        flags: record.attributes(),
                        size,
                        extents,
                    });
                    continue;
                }
                (EntryKind::File, None, size, extents)
            };
            if let Some(name) = name::decode(record.id, volume.namespace, record.directory())? {
                entries.push(Entry {
                    name,
                    kind,
                    size,
                    extents,
                    image: Rc::clone(&directory.image),
                    parent,
                });
            }
        }

        if special_records < 2 {
            return Err(Error::InvalidFormat(
                "missing directory self or parent record",
            ));
        }
    }
    if pending.is_some() {
        return Err(Error::InvalidFormat("unterminated multi-extent chain"));
    }
    Ok(entries)
}

fn push_file_extent(
    extents: &mut Vec<Extent>,
    extent: Extent,
    limits: Limits,
) -> Result<(), Error> {
    if extents.len() >= limits.max_extents {
        return Err(Error::LimitExceeded(Limit::Extents));
    }
    extents.push(extent);
    Ok(())
}
