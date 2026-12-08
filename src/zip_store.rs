//! Minimal stored (uncompressed) ZIP writer for saving photo groups and logs.
//! Photos are already compressed, so entries are stored as-is. Sizes stay
//! within the 2 GiB download limit, so no ZIP64 records are needed. Nothing is
//! written on drop: an abandoned archive is discarded with its staging file.
use std::io::{self, Read, Seek, SeekFrom, Write};

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;
/// Version 2.0: stored entries without ZIP64.
const VERSION: u16 = 20;
/// General-purpose bit 11: names are UTF-8.
const UTF8: u16 = 1 << 11;

struct Entry {
    name: Vec<u8>,
    crc: u32,
    size: u32,
    offset: u32,
    time: u16,
    date: u16,
}

pub struct ZipWriter<W: Write + Seek> {
    out: W,
    offset: u64,
    entries: Vec<Entry>,
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::FileTooLarge, "ZIP exceeds 4 GiB")
}
fn small(n: u64) -> io::Result<u32> {
    u32::try_from(n).map_err(|_| too_large())
}

/// MS-DOS date and time fields; out-of-range dates use the 1980 epoch.
fn dos(when: Option<chrono::NaiveDateTime>) -> (u16, u16) {
    use chrono::{Datelike, Timelike};
    match when.filter(|w| (1980..=2107).contains(&w.year())) {
        Some(w) => (
            ((w.hour() << 11) | (w.minute() << 5) | (w.second() / 2)) as u16,
            (((w.year() as u32 - 1980) << 9) | (w.month() << 5) | w.day()) as u16,
        ),
        None => (0, (1 << 5) | 1),
    }
}

impl<W: Write + Seek> ZipWriter<W> {
    pub fn new(out: W) -> Self {
        Self {
            out,
            offset: 0,
            entries: Vec::new(),
        }
    }

    /// Streams `data` as one entry and returns its length. The CRC and sizes
    /// are patched into the local header afterwards.
    pub fn add(
        &mut self,
        name: &str,
        when: Option<chrono::NaiveDateTime>,
        data: &mut impl Read,
    ) -> io::Result<u64> {
        if self.entries.len() >= usize::from(u16::MAX) {
            return Err(too_large());
        }
        let name = name.as_bytes().to_vec();
        let name_len = u16::try_from(name.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let (time, date) = dos(when);
        let start = self.offset;
        let mut header = Vec::with_capacity(30 + name.len());
        header.extend(LOCAL.to_le_bytes());
        header.extend(VERSION.to_le_bytes());
        header.extend(UTF8.to_le_bytes());
        header.extend(0u16.to_le_bytes()); // stored
        header.extend(time.to_le_bytes());
        header.extend(date.to_le_bytes());
        header.extend([0; 12]); // CRC and sizes, patched below
        header.extend(name_len.to_le_bytes());
        header.extend(0u16.to_le_bytes());
        header.extend(&name);
        self.out.write_all(&header)?;
        let mut crc = crc32fast::Hasher::new();
        let mut size = 0u64;
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let n = match data.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            self.out.write_all(&buffer[..n])?;
            crc.update(&buffer[..n]);
            size += n as u64;
        }
        let end = start + header.len() as u64 + size;
        let (crc, size32, offset) = (crc.finalize(), small(size)?, small(start)?);
        small(end)?;
        self.out.seek(SeekFrom::Start(start + 14))?;
        let mut patch = [0; 12];
        patch[..4].copy_from_slice(&crc.to_le_bytes());
        patch[4..8].copy_from_slice(&size32.to_le_bytes());
        patch[8..].copy_from_slice(&size32.to_le_bytes());
        self.out.write_all(&patch)?;
        self.out.seek(SeekFrom::Start(end))?;
        self.offset = end;
        self.entries.push(Entry {
            name,
            crc,
            size: size32,
            offset,
            time,
            date,
        });
        Ok(size)
    }

    /// Writes the central directory and returns the underlying writer.
    pub fn finish(mut self) -> io::Result<W> {
        let start = self.offset;
        let mut directory = Vec::new();
        for e in &self.entries {
            directory.extend(CENTRAL.to_le_bytes());
            directory.extend(VERSION.to_le_bytes()); // made by: MS-DOS 2.0
            directory.extend(VERSION.to_le_bytes());
            directory.extend(UTF8.to_le_bytes());
            directory.extend(0u16.to_le_bytes());
            directory.extend(e.time.to_le_bytes());
            directory.extend(e.date.to_le_bytes());
            directory.extend(e.crc.to_le_bytes());
            directory.extend(e.size.to_le_bytes());
            directory.extend(e.size.to_le_bytes());
            directory.extend((e.name.len() as u16).to_le_bytes());
            directory.extend([0; 12]); // extra, comment, disk, attributes
            directory.extend(e.offset.to_le_bytes());
            directory.extend(&e.name);
        }
        let count = self.entries.len() as u16;
        let mut end = Vec::with_capacity(22);
        end.extend(END.to_le_bytes());
        end.extend([0; 4]); // disk numbers
        end.extend(count.to_le_bytes());
        end.extend(count.to_le_bytes());
        end.extend(small(directory.len() as u64)?.to_le_bytes());
        end.extend(small(start)?.to_le_bytes());
        end.extend(0u16.to_le_bytes());
        small(start + directory.len() as u64 + end.len() as u64)?;
        self.out.write_all(&directory)?;
        self.out.write_all(&end)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn read(bytes: Vec<u8>) -> zip::ZipArchive<Cursor<Vec<u8>>> {
        zip::ZipArchive::new(Cursor::new(bytes)).expect("an independent reader opens it")
    }

    #[test]
    fn independent_reader_round_trips_entries_names_and_times() {
        let when = chrono::NaiveDate::from_ymd_opt(2026, 11, 30)
            .unwrap()
            .and_hms_opt(17, 13, 41)
            .unwrap();
        let large: Vec<u8> = (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        assert_eq!(
            zip.add("Photo 01.jpg", Some(when), &mut &large[..])
                .unwrap(),
            200_000
        );
        zip.add("Fotografie ăîș 02.png", None, &mut &b"second"[..])
            .unwrap();
        zip.add("Empty 03.jpg", Some(when), &mut io::empty())
            .unwrap();
        let mut archive = read(zip.finish().unwrap().into_inner());
        assert_eq!(archive.len(), 3);
        let expected: [(&str, &[u8]); 3] = [
            ("Photo 01.jpg", &large),
            ("Fotografie ăîș 02.png", b"second"),
            ("Empty 03.jpg", b""),
        ];
        for (i, (name, bytes)) in expected.iter().enumerate() {
            let mut file = archive.by_index(i).unwrap();
            assert_eq!(file.name().unwrap(), *name);
            assert_eq!(file.compression(), zip::CompressionMethod::Stored);
            let mut out = Vec::new();
            file.read_to_end(&mut out).unwrap(); // also checks the CRC
            assert_eq!(&out, bytes);
        }
        let time = archive.by_index(0).unwrap().last_modified().unwrap();
        assert_eq!((time.year(), time.month(), time.day()), (2026, 11, 30));
        assert_eq!((time.hour(), time.minute(), time.second()), (17, 13, 40));
    }

    #[test]
    fn empty_archive_is_valid() {
        let archive = read(
            ZipWriter::new(Cursor::new(Vec::new()))
                .finish()
                .unwrap()
                .into_inner(),
        );
        assert_eq!(archive.len(), 0);
    }

    #[test]
    fn read_errors_propagate() {
        struct Failing;
        impl Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("source failed"))
            }
        }
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        assert!(zip.add("Photo 01.jpg", None, &mut Failing).is_err());
    }
}
