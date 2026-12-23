//! Lazy decompression for raw-deflate bundled Unicode tables.
//!
//! Under `std`, deflated blobs are inflated once on first access and retained
//! for the lifetime of the process via `std::sync::OnceLock`. Under `no_std`
//! with `alloc`, they are inflated on demand.

#[cfg(not(feature = "std"))]
use alloc::{borrow::Cow, vec::Vec};
#[cfg(feature = "std")]
use std::{borrow::Cow, sync::OnceLock, vec::Vec};

/// A raw-deflate compressed byte blob.
pub(crate) struct Blob {
    bytes: &'static [u8],
    #[cfg(feature = "std")]
    cell: OnceLock<Vec<u8>>,
}

impl Blob {
    pub(crate) const fn new(bytes: &'static [u8]) -> Self {
        Self {
            bytes,
            #[cfg(feature = "std")]
            cell: OnceLock::new(),
        }
    }

    #[cfg(feature = "std")]
    pub(crate) fn get(&'static self) -> Cow<'static, [u8]> {
        Cow::Borrowed(self.cell.get_or_init(|| inflate(self.bytes)))
    }

    #[cfg(not(feature = "std"))]
    pub(crate) fn get(&'static self) -> Cow<'static, [u8]> {
        Cow::Owned(inflate(self.bytes))
    }
}

pub(crate) fn inflate(blob: &[u8]) -> Vec<u8> {
    miniz_oxide::inflate::decompress_to_vec(blob).expect("failed to inflate bundled unicode data")
}
