//! On-disk log record and superblock encoding.
//!
//! Wire compatible with the C reference implementation: a packed 56-byte
//! little-endian header, the name bytes, then zero padding to 8 bytes.
//! Decoding is zero-copy and never panics on arbitrary input.

use alloc::vec::Vec;

use crate::Error;

pub const MAGIC: u32 = 0x5346_4b43; // "CKFS" in little endian
pub const VERSION: u32 = 1;
pub const HDR: usize = 56;
pub const ALIGN: usize = 8;
pub const MAX_NAME: usize = 255;

pub const fn aligned(n: usize) -> usize {
    (n + ALIGN - 1) & !(ALIGN - 1)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u16)]
pub enum RecKind {
    Create = 1,
    Mkdir = 2,
    Unlink = 3,
    Rmdir = 4,
    Rename = 5,
    Write = 6,
    Truncate = 7,
    Setattr = 8,
    Link = 9,
}

impl RecKind {
    fn from_u16(v: u16) -> Result<Self, Error> {
        Ok(match v {
            1 => Self::Create,
            2 => Self::Mkdir,
            3 => Self::Unlink,
            4 => Self::Rmdir,
            5 => Self::Rename,
            6 => Self::Write,
            7 => Self::Truncate,
            8 => Self::Setattr,
            9 => Self::Link,
            _ => return Err(Error::Invalid),
        })
    }
}

/// One log record. Fields not used by a record kind are zero, as in C.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rec {
    pub kind: RecKind,
    pub ino: u64,
    pub parent: u64,
    pub foff: u64,
    pub doff: u64,
    pub len: u64,
    pub mode: u32,
    pub nlink: u32,
}

impl Rec {
    pub fn new(kind: RecKind) -> Self {
        Self {
            kind,
            ino: 0,
            parent: 0,
            foff: 0,
            doff: 0,
            len: 0,
            mode: 0,
            nlink: 0,
        }
    }

    pub fn encoded_len(name_len: usize) -> usize {
        aligned(HDR + name_len)
    }

    /// Append the encoded record to `out`. Fallible: reserves first.
    pub fn encode(&self, name: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        if name.len() > MAX_NAME || name.contains(&0) {
            return Err(Error::Invalid);
        }
        let total = Self::encoded_len(name.len());
        out.try_reserve(total).map_err(|_| Error::NoMem)?;
        let start = out.len();
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&(self.kind as u16).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.ino.to_le_bytes());
        out.extend_from_slice(&self.parent.to_le_bytes());
        out.extend_from_slice(&self.foff.to_le_bytes());
        out.extend_from_slice(&self.doff.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.mode.to_le_bytes());
        out.extend_from_slice(&self.nlink.to_le_bytes());
        out.extend_from_slice(name);
        while out.len() - start < total {
            out.push(0);
        }
        Ok(())
    }
}

/// A decoded record: zero-copy name and the number of bytes consumed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Decoded<'a> {
    pub rec: Rec,
    pub name: &'a [u8],
    pub consumed: usize,
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le64(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

/// Decode one record from the front of `buf`.
pub fn decode(buf: &[u8]) -> Result<Decoded<'_>, Error> {
    if buf.len() < HDR {
        return Err(Error::Invalid);
    }
    if le32(buf, 0) != MAGIC {
        return Err(Error::Invalid);
    }
    let kind = RecKind::from_u16(le16(buf, 4))?;
    let name_len = le16(buf, 6) as usize;
    if name_len > MAX_NAME {
        return Err(Error::Invalid);
    }
    let consumed = Rec::encoded_len(name_len);
    if buf.len() < consumed {
        return Err(Error::Invalid);
    }
    let rec = Rec {
        kind,
        ino: le64(buf, 8),
        parent: le64(buf, 16),
        foff: le64(buf, 24),
        doff: le64(buf, 32),
        len: le64(buf, 40),
        mode: le32(buf, 48),
        nlink: le32(buf, 52),
    };
    Ok(Decoded {
        rec,
        name: &buf[HDR..HDR + name_len],
        consumed,
    })
}

/// Image superblock at offset 0 (16 bytes).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Super {
    pub root_ino: u64,
}

impl Super {
    pub const LEN: usize = 16;

    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        out.try_reserve(Self::LEN).map_err(|_| Error::NoMem)?;
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&self.root_ino.to_le_bytes());
        Ok(())
    }

    pub fn decode(buf: &[u8]) -> Result<Self, Error> {
        if buf.len() < Self::LEN || le32(buf, 0) != MAGIC {
            return Err(Error::Invalid);
        }
        if le32(buf, 4) != VERSION {
            return Err(Error::Invalid);
        }
        Ok(Self {
            root_ino: le64(buf, 8),
        })
    }
}
