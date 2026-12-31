//! A small ZIP writer: what an EPUB needs and no more. The first entry may
//! be stored (the EPUB `mimetype`), the rest are deflated.

use std::borrow::Cow;
use std::io::Write;

/// A file on its way into an archive.
pub struct Entry<'a> {
    name: Cow<'a, str>,
    data: Cow<'a, [u8]>,
    /// What deflate makes of it, where that is smaller.
    packed: Option<Vec<u8>>,
    crc: u32,
}

impl<'a> Entry<'a> {
    /// A file stored as it is.
    pub fn stored(name: impl Into<Cow<'a, str>>, data: impl Into<Cow<'a, [u8]>>) -> Self {
        let data = data.into();
        Entry { name: name.into(), crc: crc32fast::hash(&data), data, packed: None }
    }

    /// A file compressed with deflate.
    pub fn deflated(name: impl Into<Cow<'a, str>>, data: impl Into<Cow<'a, [u8]>>) -> Self {
        let mut entry = Entry::stored(name, data);
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        entry.packed = enc.write_all(&entry.data).and_then(|_| enc.finish()).ok().filter(|p| p.len() < entry.data.len());
        entry
    }

    /// What the local and the central header both say.
    fn header(&self, bytes: &[u8], out: &mut Vec<u8>) {
        // A fixed timestamp (1 Jan 2020), so builds are reproducible.
        let (time, date) = (0u16, ((2020 - 1980) << 9 | 1 << 5 | 1) as u16);
        let method: u16 = if self.packed.is_some() { 8 } else { 0 };
        out.extend(20u16.to_le_bytes()); // version needed
        out.extend(0u16.to_le_bytes()); // flags
        out.extend(method.to_le_bytes());
        out.extend(time.to_le_bytes());
        out.extend(date.to_le_bytes());
        out.extend(self.crc.to_le_bytes());
        out.extend((bytes.len() as u32).to_le_bytes());
        out.extend((self.data.len() as u32).to_le_bytes());
        out.extend((self.name.len() as u16).to_le_bytes());
    }
}

/// The archive of `entries`, in their order.
pub fn archive(entries: &[Entry]) -> Vec<u8> {
    let bytes = |e: &'_ Entry| e.packed.as_ref().map_or(e.data.len(), Vec::len);
    let mut out = Vec::with_capacity(22 + entries.iter().map(|e| bytes(e) + 2 * e.name.len() + 76).sum::<usize>());
    let mut central = Vec::new();
    for e in entries {
        let offset = out.len() as u32;
        let bytes: &[u8] = e.packed.as_deref().unwrap_or(&e.data);
        out.extend(0x04034b50u32.to_le_bytes());
        e.header(bytes, &mut out);
        out.extend(0u16.to_le_bytes()); // no extra field
        out.extend(e.name.as_bytes());
        out.extend(bytes);

        central.extend(0x02014b50u32.to_le_bytes());
        central.extend(20u16.to_le_bytes()); // made by
        e.header(bytes, &mut central);
        central.extend([0u8; 8]); // extra and comment lengths, disk, internal attributes
        central.extend(0u32.to_le_bytes()); // external attributes
        central.extend(offset.to_le_bytes());
        central.extend(e.name.as_bytes());
    }
    let start = out.len() as u32;
    out.extend(&central);
    out.extend(0x06054b50u32.to_le_bytes());
    out.extend([0u8; 4]); // disk numbers
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes()); // no comment
    out
}
