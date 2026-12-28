//! Compact storage for query results.
//!
//! A 500 000 × 20 result is ten million cells; a `String` per cell would cost ~24 bytes of
//! header plus an allocation each. Here every cell's display text lives in one arena
//! (`text`), addressed by a `u32` end offset per cell, with NULLs in a bitmap — about
//! 4 bytes + the text itself per cell, and one allocation per growth step.

use std::fmt::Write as _;

/// Column metadata for the grid.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnMeta {
    pub name: String,
    /// Display type name (`int`, `nvarchar`, `INTEGER` …), may be empty.
    pub type_name: String,
    /// Right-align and sort numerically.
    pub numeric: bool,
}

/// One result set, immutable once built.
#[derive(Clone, Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<ColumnMeta>,
    rows: usize,
    text: String,
    /// End offset (into `text`) of every cell, row-major. Cell i spans
    /// `ends[i-1]..ends[i]` (`0..ends[0]` for the first).
    ends: Vec<u32>,
    /// One bit per cell: set = NULL.
    nulls: Vec<u64>,
    /// The row cap stopped reading this set early.
    pub truncated: bool,
}

/// The arena outgrew `u32` offsets (4 GiB of text in one result).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArenaFull;

impl ResultSet {
    pub fn row_count(&self) -> usize {
        self.rows
    }

    pub fn col_count(&self) -> usize {
        self.columns.len()
    }

    /// Display text of a cell; `None` for NULL or out of range.
    pub fn cell(&self, row: usize, col: usize) -> Option<&str> {
        let n = self.columns.len();
        if col >= n || row >= self.rows {
            return None;
        }
        let i = row.checked_mul(n)?.checked_add(col)?;
        if self.is_null_index(i) {
            return None;
        }
        let end = *self.ends.get(i)? as usize;
        let start = if i == 0 { 0 } else { *self.ends.get(i - 1)? as usize };
        self.text.get(start..end)
    }

    pub fn is_null(&self, row: usize, col: usize) -> bool {
        let n = self.columns.len();
        row < self.rows && col < n && self.is_null_index(row * n + col)
    }

    fn is_null_index(&self, i: usize) -> bool {
        self.nulls.get(i / 64).is_some_and(|w| w & (1u64 << (i % 64)) != 0)
    }

    /// Bytes held (for the status bar / diagnostics).
    pub fn memory_bytes(&self) -> usize {
        self.text.capacity() + self.ends.capacity() * 4 + self.nulls.capacity() * 8
    }

    /// Row order sorted by `col`. Numeric columns compare as numbers; text compares
    /// case-insensitively (then exactly, for a stable total order). NULLs sort first.
    pub fn sorted_order(&self, col: usize, ascending: bool) -> Vec<u32> {
        let mut order: Vec<u32> = (0..self.rows).filter_map(|r| u32::try_from(r).ok()).collect();
        if col >= self.columns.len() {
            return order;
        }
        let numeric = self.columns.get(col).is_some_and(|c| c.numeric);
        if numeric {
            // Parse once, then sort the keys.
            let keys: Vec<Option<f64>> = (0..self.rows)
                .map(|r| self.cell(r, col).and_then(|s| s.trim().parse::<f64>().ok()))
                .collect();
            order.sort_by(|&a, &b| {
                let (ka, kb) = (
                    keys.get(a as usize).copied().flatten(),
                    keys.get(b as usize).copied().flatten(),
                );
                let o = match (ka, kb) {
                    (None, None) => std::cmp::Ordering::Equal,
                    (None, Some(_)) => std::cmp::Ordering::Less,
                    (Some(_), None) => std::cmp::Ordering::Greater,
                    (Some(x), Some(y)) => x.total_cmp(&y),
                };
                if ascending { o } else { o.reverse() }
            });
        } else {
            let keys: Vec<Option<String>> = (0..self.rows)
                .map(|r| self.cell(r, col).map(str::to_lowercase))
                .collect();
            order.sort_by(|&a, &b| {
                let o = keys.get(a as usize).cmp(&keys.get(b as usize));
                if ascending { o } else { o.reverse() }
            });
        }
        order
    }

    /// Serialize rows (in `order`, or natural order) as CSV (`sep = ','`, RFC 4180
    /// quoting) or TSV (`sep = '\t'`, tabs/newlines in values replaced by spaces).
    /// NULL becomes an empty field.
    pub fn to_delimited(&self, order: Option<&[u32]>, sep: char, header: bool) -> String {
        let mut out = String::with_capacity(self.text.len() + self.ends.len() * 2 + 64);
        if header {
            let names: Vec<&str> = self.columns.iter().map(|c| c.name.as_str()).collect();
            push_record(&mut out, names.iter().map(|s| Some(*s)), sep);
        }
        let mut emit = |r: usize| push_record(&mut out, (0..self.col_count()).map(|c| self.cell(r, c)), sep);
        match order {
            Some(o) => o.iter().for_each(|&r| emit(r as usize)),
            None => (0..self.rows).for_each(&mut emit),
        }
        out
    }

    /// Tab-separated block of a rectangular selection (rows in display order), no header.
    /// NULL is copied as the word NULL, like SSMS.
    pub fn copy_block(&self, rows: &[usize], cols: std::ops::RangeInclusive<usize>, with_header: bool) -> String {
        let mut out = String::new();
        if with_header {
            let names: Vec<&str> = cols
                .clone()
                .filter_map(|c| self.columns.get(c).map(|m| m.name.as_str()))
                .collect();
            out.push_str(&names.join("\t"));
            out.push_str("\r\n");
        }
        for (i, &r) in rows.iter().enumerate() {
            if i > 0 {
                out.push_str("\r\n");
            }
            let cells: Vec<String> = cols
                .clone()
                .map(|c| self.cell(r, c).map_or_else(|| "NULL".to_string(), tsv_clean))
                .collect();
            out.push_str(&cells.join("\t"));
        }
        out
    }

    /// Longest display length (in chars) among the first `sample` rows of `col`, header
    /// included — the grid turns it into a column width.
    pub fn sample_width_chars(&self, col: usize, sample: usize) -> usize {
        let header = self
            .columns
            .get(col)
            .map_or(0, |c| c.name.chars().count() + c.type_name.chars().count() + 2);
        (0..self.rows.min(sample))
            .map(|r| self.cell(r, col).map_or(4, |s| s.chars().count().min(200)))
            .fold(header, usize::max)
    }
}

fn tsv_clean(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn push_record<'a>(out: &mut String, cells: impl Iterator<Item = Option<&'a str>>, sep: char) {
    for (i, c) in cells.enumerate() {
        if i > 0 {
            out.push(sep);
        }
        let Some(v) = c else { continue };
        if sep == '\t' {
            out.push_str(&tsv_clean(v));
        } else if v.contains([sep, '"', '\n', '\r']) {
            out.push('"');
            out.push_str(&v.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(v);
        }
    }
    out.push_str("\r\n");
}

/// Builds a [`ResultSet`] row by row.
#[derive(Debug)]
pub struct ResultSetBuilder {
    set: ResultSet,
    in_row: usize,
}

impl ResultSetBuilder {
    pub fn new(columns: Vec<ColumnMeta>) -> Self {
        ResultSetBuilder {
            set: ResultSet {
                columns,
                ..Default::default()
            },
            in_row: 0,
        }
    }

    pub fn columns(&self) -> &[ColumnMeta] {
        &self.set.columns
    }

    pub fn row_count(&self) -> usize {
        self.set.rows
    }

    /// Mark a column numeric after the fact (e.g. SQLite reports no declared type).
    pub fn set_numeric(&mut self, col: usize, numeric: bool) {
        if let Some(c) = self.set.columns.get_mut(col) {
            c.numeric = numeric;
        }
    }

    fn end_cell(&mut self) -> Result<(), ArenaFull> {
        let end = u32::try_from(self.set.text.len()).map_err(|_| ArenaFull)?;
        self.set.ends.push(end);
        self.in_row += 1;
        if self.in_row >= self.set.columns.len().max(1) {
            self.in_row = 0;
            self.set.rows += 1;
        }
        Ok(())
    }

    pub fn push_null(&mut self) -> Result<(), ArenaFull> {
        let i = self.set.ends.len();
        let word = i / 64;
        if self.set.nulls.len() <= word {
            self.set.nulls.resize(word + 1, 0);
        }
        if let Some(w) = self.set.nulls.get_mut(word) {
            *w |= 1u64 << (i % 64);
        }
        self.end_cell()
    }

    pub fn push_str(&mut self, s: &str) -> Result<(), ArenaFull> {
        self.set.text.push_str(s);
        self.end_cell()
    }

    /// Append any `Display` value without an intermediate `String`.
    pub fn push_display(&mut self, v: impl std::fmt::Display) -> Result<(), ArenaFull> {
        let _ = write!(self.set.text, "{v}");
        self.end_cell()
    }

    /// Drop a partially written row (e.g. a fetch error mid-row).
    pub fn abandon_partial_row(&mut self) {
        let keep = self.set.rows * self.set.columns.len();
        let text_end = keep
            .checked_sub(1)
            .and_then(|i| self.set.ends.get(i))
            .map_or(0, |&e| e as usize);
        self.set.ends.truncate(keep);
        self.set.text.truncate(text_end);
        self.in_row = 0;
    }

    pub fn finish(mut self, truncated: bool) -> ResultSet {
        self.abandon_partial_row();
        self.set.truncated = truncated;
        self.set.text.shrink_to_fit();
        self.set.ends.shrink_to_fit();
        self.set.nulls.shrink_to_fit();
        self.set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols(names: &[&str], numeric: &[bool]) -> Vec<ColumnMeta> {
        names
            .iter()
            .zip(numeric)
            .map(|(n, &num)| ColumnMeta {
                name: n.to_string(),
                type_name: String::new(),
                numeric: num,
            })
            .collect()
    }

    fn sample() -> ResultSet {
        let mut b = ResultSetBuilder::new(cols(&["id", "name"], &[true, false]));
        for (id, name) in [(10, Some("b")), (2, None), (33, Some("A, \"x\""))] {
            b.push_display(id).ok();
            match name {
                Some(n) => b.push_str(n).ok(),
                None => b.push_null().ok(),
            };
        }
        b.finish(false)
    }

    #[test]
    fn cells_and_nulls_round_trip() {
        let r = sample();
        assert_eq!(r.row_count(), 3);
        assert_eq!(r.cell(0, 0), Some("10"));
        assert_eq!(r.cell(0, 1), Some("b"));
        assert_eq!(r.cell(1, 1), None);
        assert!(r.is_null(1, 1));
        assert!(!r.is_null(1, 0));
        assert_eq!(r.cell(2, 1), Some("A, \"x\""));
        assert_eq!(r.cell(3, 0), None, "out of range is None, not a panic");
        assert_eq!(r.cell(0, 9), None);
    }

    #[test]
    fn empty_strings_are_not_null() {
        let mut b = ResultSetBuilder::new(cols(&["a"], &[false]));
        b.push_str("").ok();
        let r = b.finish(false);
        assert_eq!(r.cell(0, 0), Some(""));
    }

    #[test]
    fn sorting_numeric_and_text_with_nulls_first() {
        let r = sample();
        assert_eq!(r.sorted_order(0, true), vec![1, 0, 2]);
        assert_eq!(r.sorted_order(0, false), vec![2, 0, 1]);
        assert_eq!(
            r.sorted_order(1, true),
            vec![1, 2, 0],
            "NULL, then 'A…' before 'b' (case-insensitive)"
        );
    }

    #[test]
    fn csv_and_tsv_escaping() {
        let r = sample();
        let csv = r.to_delimited(None, ',', true);
        assert_eq!(csv, "id,name\r\n10,b\r\n2,\r\n33,\"A, \"\"x\"\"\"\r\n");
        let tsv = r.to_delimited(Some(&[2]), '\t', false);
        assert_eq!(tsv, "33\tA, \"x\"\r\n");
    }

    #[test]
    fn copy_block_uses_null_word_and_display_order() {
        let r = sample();
        assert_eq!(r.copy_block(&[1, 0], 0..=1, false), "2\tNULL\r\n10\tb");
        assert_eq!(r.copy_block(&[0], 1..=1, true), "name\r\nb");
    }

    #[test]
    fn partial_rows_are_dropped_on_finish() {
        let mut b = ResultSetBuilder::new(cols(&["a", "b"], &[false, false]));
        b.push_str("x").ok();
        b.push_str("y").ok();
        b.push_str("half").ok();
        let r = b.finish(true);
        assert_eq!(r.row_count(), 1);
        assert!(r.truncated);
        assert_eq!(r.cell(0, 1), Some("y"));
    }

    #[test]
    fn big_result_is_compact() {
        let mut b = ResultSetBuilder::new(cols(&["a", "b", "c", "d"], &[true, false, false, true]));
        for i in 0..250_000u32 {
            b.push_display(i).ok();
            b.push_str("hello").ok();
            if i % 3 == 0 {
                b.push_null().ok()
            } else {
                b.push_str("world").ok()
            };
            b.push_display(i * 2).ok();
        }
        let r = b.finish(false);
        assert_eq!(r.row_count(), 250_000);
        assert_eq!(r.cell(249_999, 3), Some("499998"));
        assert!(r.is_null(249_999, 2));
        // ~1M cells: well under 20 bytes per cell all-in.
        assert!(r.memory_bytes() < 20_000_000, "memory {}", r.memory_bytes());
    }
}
