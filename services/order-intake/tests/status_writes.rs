//! No statement may move a shipment's status without its timeline row, which is
//! what gets announced (ADR-0023). Reads the source; needs no database.

use std::path::Path;

/// The source cut at each function or constant, whitespace collapsed.
fn items(source: &str) -> Vec<String> {
    let mut items = vec![String::new()];
    for line in source.lines() {
        let line = line.trim();
        let mut head = line;
        for visibility in ["pub(crate) ", "pub(super) ", "pub "] {
            head = head.strip_prefix(visibility).unwrap_or(head);
        }
        if ["fn ", "async fn ", "const ", "static "].iter().any(|p| head.starts_with(p)) {
            items.push(String::new());
        }
        if let Some(item) = items.last_mut() {
            item.push_str(line.strip_suffix('\\').unwrap_or(line).trim_end());
            item.push(' ');
        }
    }
    items.into_iter().map(|i| i.split_whitespace().collect::<Vec<_>>().join(" ")).collect()
}

fn sets_status(clause: &str) -> bool {
    clause.match_indices("status").any(|(at, word)| {
        let joined = clause[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_');
        !joined && clause[at + word.len()..].trim_start().starts_with('=')
    })
}

/// What follows each `statement` on exactly that table.
fn after<'a>(item: &'a str, statement: &'a str) -> impl Iterator<Item = &'a str> {
    item.match_indices(statement)
        .map(move |(at, _)| &item[at + statement.len()..])
        .filter(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

/// How many status writes the item has, and whether all are safe.
fn check(item: &str) -> (usize, bool) {
    let mut writes = 0;
    let mut safe = true;
    for rest in after(item, "UPDATE order_intake.shipments") {
        let end = [" WHERE ", " FROM "].iter().filter_map(|k| rest.find(k)).min().unwrap_or(rest.len());
        if sets_status(&rest[..end]) {
            writes += 1;
            safe &= item.contains("INSERT INTO order_intake.shipment_events");
        }
    }
    // An upsert's conflict clause may never touch the status.
    for rest in after(item, "INSERT INTO order_intake.shipments") {
        let statement = &rest[..rest.find('"').unwrap_or(rest.len())];
        if let Some(at) = statement.find("DO UPDATE SET") {
            safe &= !sets_status(&statement[at..]);
        }
    }
    (writes, safe)
}

fn rust_files(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("source directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|e| e == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn every_status_write_has_its_timeline_row() {
    let mut files = Vec::new();
    rust_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
    let mut writes = 0;
    for file in files {
        let source = std::fs::read_to_string(&file).expect("source");
        for item in items(&source) {
            let (found, safe) = check(&item);
            writes += found;
            assert!(safe, "{}: a status write without its timeline row: {item}", file.display());
        }
    }
    // save_status, payment expiry, the two event transitions, the store's, stop at the hub.
    assert!(writes >= 6, "only {writes} status writes found: the scan has gone blind");
}

#[test]
fn the_scan_catches_a_bare_write() {
    let bare = "fn f() { q(\"UPDATE order_intake.shipments SET updated_at = NOW(), status = $2 WHERE id = $1\") }";
    assert_eq!(check(&items(bare)[1]), (1, false));
    let upsert = "fn f() { q(\"INSERT INTO order_intake.shipments (id) VALUES ($1) ON CONFLICT (id) DO UPDATE SET status = EXCLUDED.status\") }";
    assert!(!check(&items(upsert)[1]).1);
    let other = "fn f() { q(\"UPDATE order_intake.shipments SET payment_status = $2 WHERE status = 'x'\") }";
    assert_eq!(check(&items(other)[1]), (0, true));
}
