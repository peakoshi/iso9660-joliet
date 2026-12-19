//! Read-only access to ISO 9660 and Joliet data images over positional input.
//!
//! ```
//! use iso9660_joliet::{Error, Iso9660};
//!
//! fn read_header(image: &[u8], path: &str, out: &mut [u8]) -> Result<usize, Error> {
//!     let mut iso = Iso9660::open(image)?;
//!     let file = iso.lookup(path)?;
//!     iso.read_range_into(&file, 0, out)
//! }
//!
//! assert!(matches!(read_header(&[], "README.TXT", &mut [0; 8]),
//!                  Err(Error::InvalidFormat(_))));
//! ```

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod directory;
mod format;
mod name;
mod source;

use alloc::{rc::Rc, string::String, vec, vec::Vec};
use core::fmt;

use directory::{Ancestor, Budget};
use format::Volume;
use source::read_exact;

pub use format::Extent;
#[cfg(feature = "std")]
pub use source::SeekReader;
pub use source::{IoError, ReadAt};

const MAX_DEPTH: usize = 128;

/// A failure while opening or reading an image.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    /// Image bytes violate an invariant of the supported format.
    InvalidFormat(&'static str),
    /// The image requests a feature outside the supported subset.
    Unsupported(&'static str),
    /// The lookup path has a forbidden or empty component.
    InvalidPath,
    /// No entry matched the path.
    NotFound,
    /// More than one entry matched a path component.
    AmbiguousName,
    /// An entry came from a different open image.
    ForeignEntry,
    /// A directory operation was attempted on a file.
    NotDirectory,
    /// A file operation was attempted on a directory.
    NotFile,
    /// The operation exceeded a configured resource limit.
    LimitExceeded(Limit),
    /// The source could not supply the requested bytes.
    Io(IoError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat(reason) => write!(f, "invalid ISO image ({reason})"),
            Self::Unsupported(feature) => write!(f, "unsupported ISO feature ({feature})"),
            Self::InvalidPath => f.write_str("invalid image path"),
            Self::NotFound => f.write_str("image entry not found"),
            Self::AmbiguousName => f.write_str("ambiguous image path"),
            Self::ForeignEntry => f.write_str("entry belongs to a different open image"),
            Self::NotDirectory => f.write_str("entry is not a directory"),
            Self::NotFile => f.write_str("entry is not a file"),
            Self::LimitExceeded(limit) => write!(f, "image limit exceeded ({limit:?})"),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for Error {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// The resource whose limit an operation reached.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Limit {
    /// Volume descriptors scanned during open.
    Descriptors,
    /// Bytes in any one directory.
    DirectoryBytes,
    /// Total directory bytes processed by one operation.
    DirectoryWork,
    /// Directory records processed by one operation.
    Records,
    /// Directory nesting below the root.
    Depth,
    /// Extents in one file.
    Extents,
    /// Bytes requested by an allocating whole-file read.
    WholeFileBytes,
}

/// Resource limits for parsing and allocating reads.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Maximum descriptor sectors including the terminator.
    pub max_descriptors: u32,
    /// Maximum size of any one directory.
    pub max_directory_bytes: u64,
    /// Maximum total directory bytes read by one listing, lookup, or walk.
    pub max_directory_work: u64,
    /// Maximum records visited by one listing, lookup, or walk, including
    /// special directory records and every section of a multi-extent file.
    pub max_records: usize,
    /// Maximum directory levels below the root. Values above 128 are capped.
    pub max_depth: usize,
    /// Maximum number of sections in any one file.
    pub max_extents: usize,
    /// Maximum allocation by [`Iso9660::read_file`] in bytes.
    pub max_whole_file_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_descriptors: 64,
            max_directory_bytes: 16 * 1024 * 1024,
            max_directory_work: 64 * 1024 * 1024,
            max_records: 65_536,
            max_depth: 32,
            max_extents: 1_024,
            max_whole_file_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Controls which directory hierarchy is exposed by an open image.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Selection {
    /// Use the primary descriptor's hierarchy.
    Primary,
    /// Use the highest recognized Joliet level, falling back to the primary.
    #[default]
    PreferJoliet,
    /// Require a recognized Joliet descriptor.
    RequireJoliet,
}

/// Filename decoding for a Joliet directory hierarchy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum JolietEncoding {
    /// Decode big-endian UCS-2 and reject any surrogate code unit.
    #[default]
    Ucs2,
    /// Decode big-endian UTF-16 and allow well-formed surrogate pairs.
    Utf16,
}

/// Comparison used by [`Iso9660::lookup`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NameMatching {
    /// Compare decoded names exactly.
    #[default]
    Exact,
    /// Ignore differences in ASCII letter case.
    AsciiInsensitive,
}

/// Settings for [`Iso9660::open_with_options`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Descriptor selection policy.
    pub selection: Selection,
    /// Joliet filename decoding policy.
    pub joliet_encoding: JolietEncoding,
    /// Lookup comparison policy.
    pub name_matching: NameMatching,
    /// Parsing and allocation bounds.
    pub limits: Limits,
}

/// The hierarchy chosen from the descriptor set.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Namespace {
    /// The hierarchy from the primary volume descriptor.
    Primary,
    /// The hierarchy from a recognized Joliet descriptor.
    Joliet {
        /// Joliet escape-sequence level (1, 2, or 3).
        level: u8,
        /// Filename encoding used by this reader.
        encoding: JolietEncoding,
    },
}

/// The data kind of an entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    /// A directory.
    Directory,
    /// A regular file.
    File,
}

/// A validated entry tied to one open image.
///
/// Entries can be cloned and retained across reader operations.
#[derive(Clone)]
pub struct Entry {
    name: String,
    kind: EntryKind,
    size: u64,
    extents: Vec<Extent>,
    image: Rc<()>,
    parent: Option<Rc<Ancestor>>,
}

impl Entry {
    /// Display name, with a recognized file version suffix removed.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the entry describes a directory or file.
    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    /// Data length in bytes, summed across all sections.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Validated extents in logical file order.
    pub fn extents(&self) -> &[Extent] {
        &self.extents
    }
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("size", &self.size)
            .field("extents", &self.extents)
            .finish_non_exhaustive()
    }
}

/// A reader for one ISO 9660 image and one selected directory hierarchy.
///
/// The input uses 2048-byte logical blocks beginning at its first byte.
/// Directory records are validated as each operation reads them.
pub struct Iso9660<R> {
    source: R,
    volume: Volume,
    options: Options,
    root: Entry,
}

impl<R: ReadAt> Iso9660<R> {
    /// Opens an image using the default selection and limits.
    pub fn open(source: R) -> Result<Self, Error> {
        Self::open_with_options(source, Options::default())
    }

    /// Opens an image and validates the descriptor sequence and root record.
    pub fn open_with_options(mut source: R, mut options: Options) -> Result<Self, Error> {
        options.limits.max_depth = options.limits.max_depth.min(MAX_DEPTH);
        let volume = format::volume(
            &mut source,
            options.selection,
            options.joliet_encoding,
            options.limits.max_descriptors,
        )?;
        let root = Entry {
            name: String::new(),
            kind: EntryKind::Directory,
            size: u64::from(volume.root.byte_len()),
            extents: vec![volume.root],
            image: Rc::new(()),
            parent: None,
        };
        Ok(Self {
            source,
            volume,
            options,
            root,
        })
    }

    /// Returns which hierarchy was selected.
    pub fn namespace(&self) -> Namespace {
        self.volume.namespace
    }

    /// Returns the root directory entry. Its name is empty.
    pub fn root(&self) -> &Entry {
        &self.root
    }

    /// Consumes the reader and returns its input.
    pub fn into_inner(self) -> R {
        self.source
    }

    /// Lists a directory's entries in on-disc order.
    ///
    /// The special self and parent records are checked and omitted.
    /// Entries that fail the path component checks are also omitted. A listed
    /// name can exceed 255 UTF-8 bytes. Check destination limits before extraction.
    pub fn read_dir(&mut self, entry: &Entry) -> Result<Vec<Entry>, Error> {
        self.check_entry(entry, EntryKind::Directory)?;
        self.list(entry, &mut Budget::new(self.options.limits))
    }

    /// Looks up a slash-delimited path relative to the image root.
    ///
    /// An optional leading slash is accepted. Both `""` and `"/"` name the root.
    /// Each component may contain at most 255 UTF-16 code units and must match
    /// exactly one entry under the configured comparison.
    pub fn lookup(&mut self, path: &str) -> Result<Entry, Error> {
        let path = path.strip_prefix('/').unwrap_or(path);
        let mut entry = self.root.clone();
        if path.is_empty() {
            return Ok(entry);
        }

        for (index, component) in path.split('/').enumerate() {
            if index > self.options.limits.max_depth {
                return Err(Error::LimitExceeded(Limit::Depth));
            }
            if !name::is_component(component) {
                return Err(Error::InvalidPath);
            }
        }

        let mut budget = Budget::new(self.options.limits);
        for component in path.split('/') {
            self.check_entry(&entry, EntryKind::Directory)?;
            let entries = self.list(&entry, &mut budget)?;
            let mut matches =
                entries
                    .into_iter()
                    .filter(|candidate| match self.options.name_matching {
                        NameMatching::Exact => candidate.name == component,
                        NameMatching::AsciiInsensitive => {
                            candidate.name.eq_ignore_ascii_case(component)
                        }
                    });
            entry = matches.next().ok_or(Error::NotFound)?;
            if matches.next().is_some() {
                return Err(Error::AmbiguousName);
            }
        }
        Ok(entry)
    }

    /// Visits descendants in depth-first, on-disc order.
    ///
    /// Paths have no leading slash. The visitor can return an error to stop.
    /// Entries that fail the path component checks are omitted with their subtrees.
    /// As with [`Self::read_dir`], names can exceed 255 UTF-8 bytes.
    /// One shared budget covers all visited directories, including empty ones.
    /// A later error may occur after earlier entries have been visited.
    pub fn walk(
        &mut self,
        mut visit: impl FnMut(&str, &Entry) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let root = self.root.clone();
        let mut budget = Budget::new(self.options.limits);
        let mut frames = vec![(String::new(), self.list(&root, &mut budget)?.into_iter())];
        while let Some((prefix, children)) = frames.last_mut() {
            let Some(child) = children.next() else {
                frames.pop();
                continue;
            };
            let mut path = prefix.clone();
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(child.name());
            visit(&path, &child)?;
            if child.kind == EntryKind::Directory {
                frames.push((path, self.list(&child, &mut budget)?.into_iter()));
            }
        }
        Ok(())
    }

    /// Reads up to `out.len()` bytes from a file, starting at its logical offset.
    ///
    /// Returns zero at or beyond EOF and leaves the unused tail of `out`
    /// untouched. On source failure, bytes already written may remain in `out`.
    pub fn read_range_into(
        &mut self,
        entry: &Entry,
        offset: u64,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        self.check_entry(entry, EntryKind::File)?;
        let count = entry.size.saturating_sub(offset).min(out.len() as u64) as usize;
        let mut remaining = &mut out[..count];
        let mut skip = offset;
        for extent in &entry.extents {
            if remaining.is_empty() {
                break;
            }
            let length = u64::from(extent.byte_len());
            if skip >= length {
                skip -= length;
                continue;
            }
            let take = (length - skip).min(remaining.len() as u64) as usize;
            let (section, rest) = remaining.split_at_mut(take);
            read_exact(&mut self.source, extent.byte_offset() + skip, section)?;
            remaining = rest;
            skip = 0;
        }
        Ok(count)
    }

    /// Reads a whole file into a buffer, subject to the whole-file limit.
    pub fn read_file(&mut self, entry: &Entry) -> Result<Vec<u8>, Error> {
        self.check_entry(entry, EntryKind::File)?;
        let limit = Error::LimitExceeded(Limit::WholeFileBytes);
        if entry.size > self.options.limits.max_whole_file_bytes {
            return Err(limit);
        }
        let size = usize::try_from(entry.size).map_err(|_| limit)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|_| limit)?;
        bytes.resize(size, 0);
        self.read_range_into(entry, 0, &mut bytes)?;
        Ok(bytes)
    }

    fn list(&mut self, entry: &Entry, budget: &mut Budget) -> Result<Vec<Entry>, Error> {
        directory::read(
            &mut self.source,
            &self.volume,
            entry,
            self.options.limits,
            budget,
        )
    }

    fn check_entry(&self, entry: &Entry, kind: EntryKind) -> Result<(), Error> {
        if !Rc::ptr_eq(&self.root.image, &entry.image) {
            return Err(Error::ForeignEntry);
        }
        match (kind, entry.kind) {
            (EntryKind::File, EntryKind::Directory) => Err(Error::NotFile),
            (EntryKind::Directory, EntryKind::File) => Err(Error::NotDirectory),
            _ => Ok(()),
        }
    }
}
