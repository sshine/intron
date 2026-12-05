use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use serde_json::Value;

use crate::error::Result;

/// Read JSONL, skipping blank lines. A malformed line is an error with its line
/// number: session files are append-only, so a bad line is a real diagnostic.
pub fn read_jsonl(path: &Path) -> Result<Vec<(usize, Value)>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut out = Vec::new();
    for (number, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let value = serde_json::from_str(&line)
            .map_err(|error| crate::Error::message(format!("line {}: {error}", number + 1)))?;
        out.push((number + 1, value));
    }
    Ok(out)
}

pub fn write_jsonl_line(file: &mut File, value: &Value) -> Result<()> {
    writeln!(file, "{}", serde_json::to_string(value)?)?;
    file.flush()?;
    Ok(())
}
