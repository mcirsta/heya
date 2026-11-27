//! Startup breakdown of what occupies the archive (`HEYA_STORAGE_REPORT=0`
//! disables it).
//! Lines carry schema names, byte totals and row counts only; never chat,
//! contact or message data. Runs once per start on its own connection, so the
//! full-file scan neither holds the shared archive lock nor blocks writers.
use rusqlite::Connection;
use std::path::PathBuf;

pub(super) fn spawn(path: PathBuf, key: String) {
    let _ = std::thread::Builder::new()
        .name("heya-storage-report".into())
        .spawn(move || {
            let started = std::time::Instant::now();
            match report(&path, &key) {
                Ok(lines) => {
                    for line in lines {
                        eprintln!("Heya storage: {line}");
                    }
                    eprintln!(
                        "Heya storage: report took {} ms",
                        started.elapsed().as_millis()
                    );
                }
                Err(_) => eprintln!("Heya storage: report failed"),
            }
        });
}

/// Fixed-format lines describing the archive at `path`.
pub(super) fn report(path: &std::path::Path, key: &str) -> rusqlite::Result<Vec<String>> {
    let db = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.execute_batch(key)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    // SQLCipher answers some of these as text (for example `cipher_page_size`).
    let pragma = |name: &str| {
        db.query_row(&format!("PRAGMA {name}"), [], |r| {
            Ok(match r.get_ref(0)? {
                rusqlite::types::ValueRef::Integer(value) => value,
                rusqlite::types::ValueRef::Text(text) => std::str::from_utf8(text)
                    .ok()
                    .and_then(|t| t.trim().parse().ok())
                    .unwrap_or(0),
                _ => 0,
            })
        })
    };
    let page = pragma("page_size")?;
    let wal = std::fs::metadata(path.with_extension("db-wal")).map_or(0, |m| m.len() as i64);
    let mut lines = vec![format!(
        "file {} MiB, free pages {} MiB, WAL file {} MiB, page size {page}",
        pragma("page_count")? * page / MIB,
        pragma("freelist_count")? * page / MIB,
        wal / MIB,
    )];
    // Tables and their indexes, largest first. Names come from the schema.
    let mut tables = db.prepare(
        "SELECT name, sum(pgsize), count(*) FROM dbstat GROUP BY name ORDER BY 2 DESC, 1 LIMIT 25",
    )?;
    for row in tables.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })? {
        let (name, bytes, pages) = row?;
        lines.push(format!(
            "object {name}: {} KiB in {pages} pages",
            bytes / KIB
        ));
    }
    // Totals of the large per-row values; length() of a BLOB does not read its
    // overflow pages. A table missing from an older schema is skipped.
    for (table, columns) in [
        ("messages", &["raw", "thumbnail", "content", "body"][..]),
        ("message_photos", &["original", "preview"][..]),
        ("message_audio", &["original"][..]),
        ("message_videos", &["original"][..]),
        ("document_previews", &["preview"][..]),
        ("avatars", &["pixels"][..]),
        ("location_map_tiles", &["bytes"][..]),
        ("history_chunks", &["data"][..]),
        ("mutations", &["raw", "body"][..]),
    ] {
        let sums: Vec<String> = columns
            .iter()
            .map(|c| format!("coalesce(sum(length({c})),0)"))
            .collect();
        let query = format!("SELECT count(*),{} FROM {table}", sums.join(","));
        let Ok(values) = db.query_row(&query, [], |r| {
            (0..=columns.len())
                .map(|i| r.get::<_, i64>(i))
                .collect::<rusqlite::Result<Vec<_>>>()
        }) else {
            continue;
        };
        let detail: Vec<String> = columns
            .iter()
            .zip(&values[1..])
            .map(|(column, bytes)| format!("{column} {} KiB", bytes / KIB))
            .collect();
        lines.push(format!(
            "{table}: {} rows, {}",
            values[0],
            detail.join(", ")
        ));
    }
    Ok(lines)
}

const KIB: i64 = 1024;
const MIB: i64 = 1024 * KIB;
