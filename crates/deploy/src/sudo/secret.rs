//! Bytes that must not stay in memory.

use std::fmt;
use std::io::Read;

use zeroize::Zeroize;

use crate::error::{Error, Result};

/// Bytes that are zeroed when dropped and never printed. The buffer never grows, so no copy is
/// left behind in freed memory.
pub struct Secret {
    pub(super) bytes: Vec<u8>,
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Secret {
    pub fn with_capacity(capacity: usize) -> Self {
        Secret {
            bytes: Vec::with_capacity(capacity),
        }
    }

    pub fn copy_of(bytes: &[u8]) -> Self {
        let mut secret = Secret::with_capacity(bytes.len());
        secret.bytes.extend_from_slice(bytes);
        secret
    }

    /// Appends a byte; fails instead of growing the buffer.
    pub fn push(&mut self, byte: u8) -> Result<()> {
        if self.bytes.len() == self.bytes.capacity() {
            return Err(Error::refused("the password is too long"));
        }
        self.bytes.push(byte);
        Ok(())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Reads `reader` to its end into a buffer of `limit` bytes.
    pub(super) fn read_from(reader: &mut impl Read, limit: usize) -> std::io::Result<Secret> {
        let mut secret = Secret {
            bytes: vec![0; limit],
        };
        let mut filled = 0;
        loop {
            if filled == limit {
                return Err(std::io::Error::other(format!(
                    "more than {limit} bytes of output"
                )));
            }
            match reader.read(&mut secret.bytes[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        secret.bytes.truncate(filled);
        Ok(secret)
    }

    /// Zeroes the whole buffer, spare capacity included, and empties it.
    pub fn wipe(&mut self) {
        // Fill spare capacity without reallocating, then volatile-zero the entire allocation.
        self.bytes.resize(self.bytes.capacity(), 0);
        self.bytes.zeroize();
    }

    #[cfg(test)]
    pub fn buffer_is_zero(&self) -> bool {
        let start = self.bytes.as_ptr();
        // SAFETY: `wipe` initialised every byte of the allocation.
        (0..self.bytes.capacity()).all(|offset| unsafe { start.add(offset).read_volatile() } == 0)
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.wipe();
    }
}
