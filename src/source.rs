use core::fmt;

use crate::Error;

/// Failures reported by the image source or detected while reading it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum IoError {
    /// The source could not determine its length or seek to an offset.
    Seek,
    /// The source could not read the requested data.
    Read,
    /// The source stopped before returning all promised bytes.
    UnexpectedEof,
    /// The source claimed to return more bytes than requested.
    InvalidReadCount,
}

impl fmt::Display for IoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Seek => "image source seek or length query failed",
            Self::Read => "image source read failed",
            Self::UnexpectedEof => "image source ended before the requested data",
            Self::InvalidReadCount => "image source returned an invalid byte count",
        })
    }
}

impl core::error::Error for IoError {}

/// Positional access to a read-only image.
///
/// The source must provide a stable length and contents while the image is open.
/// It may fill only part of the requested slice. A zero-byte read on a nonempty
/// buffer signals EOF.
pub trait ReadAt {
    /// Returns the image length in bytes.
    fn image_len(&mut self) -> Result<u64, IoError>;

    /// Reads at an absolute byte offset and returns the number of bytes filled.
    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, IoError>;
}

impl ReadAt for &[u8] {
    fn image_len(&mut self) -> Result<u64, IoError> {
        Ok(self.len() as u64)
    }

    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, IoError> {
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let available = self.get(start..).unwrap_or_default();
        let count = available.len().min(out.len());
        out[..count].copy_from_slice(&available[..count]);
        Ok(count)
    }
}

/// Adapts a seekable standard-library reader to [`ReadAt`].
///
/// Available with the `std` feature. Operations reposition the wrapped reader.
///
/// ```
/// use iso9660_joliet::{IoError, ReadAt, SeekReader};
/// use std::io::Cursor;
///
/// let mut reader = SeekReader::new(Cursor::new(b"data"));
/// let mut out = [0; 2];
/// assert_eq!(reader.image_len(), Ok(4));
/// assert_eq!(reader.read_at(1, &mut out), Ok(2));
/// assert_eq!(&out, b"at");
/// # Ok::<(), IoError>(())
/// ```
#[cfg(feature = "std")]
#[derive(Debug)]
pub struct SeekReader<R>(R);

#[cfg(feature = "std")]
impl<R> SeekReader<R> {
    /// Wraps the given reader.
    pub fn new(reader: R) -> Self {
        Self(reader)
    }

    /// Returns the wrapped reader at its current position.
    pub fn into_inner(self) -> R {
        self.0
    }
}

#[cfg(feature = "std")]
impl<R: std::io::Read + std::io::Seek> ReadAt for SeekReader<R> {
    fn image_len(&mut self) -> Result<u64, IoError> {
        self.0
            .seek(std::io::SeekFrom::End(0))
            .map_err(|_| IoError::Seek)
    }

    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, IoError> {
        self.0
            .seek(std::io::SeekFrom::Start(offset))
            .map_err(|_| IoError::Seek)?;
        self.0.read(out).map_err(|_| IoError::Read)
    }
}

pub(crate) fn read_exact(
    source: &mut impl ReadAt,
    mut offset: u64,
    mut out: &mut [u8],
) -> Result<(), Error> {
    const MAX_REQUEST: usize = 16 * 1024;

    while !out.is_empty() {
        let requested = out.len().min(MAX_REQUEST);
        let count = source
            .read_at(offset, &mut out[..requested])
            .map_err(Error::Io)?;
        if count == 0 {
            return Err(Error::Io(IoError::UnexpectedEof));
        }
        if count > requested {
            return Err(Error::Io(IoError::InvalidReadCount));
        }
        offset += count as u64;
        out = &mut out[count..];
    }

    Ok(())
}
