//! Turns the text of a unified diff into rows for the unified and split views.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    /// File header lines (`diff --git`, `index`, `---`, `+++`, "\ No newline...").
    Meta(String),
    Hunk(String),
    Context {
        old_number: u32,
        new_number: u32,
        text: String,
    },
    Added {
        new_number: u32,
        text: String,
    },
    Removed {
        old_number: u32,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffCell {
    pub number: u32,
    pub text: String,
    pub kind: CellKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitRow {
    Meta(String),
    Hunk(String),
    Pair {
        left: Option<DiffCell>,
        right: Option<DiffCell>,
    },
}

fn parse_hunk_start(header: &str) -> (u32, u32) {
    // "@@ -12,6 +12,14 @@ context"; unparsable headers (synthetic ones) start at line 1.
    let mut old_start = 1;
    let mut new_start = 1;
    for part in header.split_whitespace() {
        if let Some(rest) = part.strip_prefix('-') {
            if let Some(number) = rest.split(',').next().and_then(|n| n.parse().ok()) {
                old_start = number;
            }
        } else if let Some(rest) = part.strip_prefix('+') {
            if let Some(number) = rest.split(',').next().and_then(|n| n.parse().ok()) {
                new_start = number;
            }
        }
    }
    (old_start, new_start)
}

pub fn parse_unified_diff(diff_text: &str) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    let mut inside_hunk = false;
    let mut old_number = 1;
    let mut new_number = 1;

    for raw_line in diff_text.lines() {
        let line = raw_line.replace('\t', "    ");
        if line.starts_with("diff --git") {
            inside_hunk = false;
            lines.push(DiffLine::Meta(line));
        } else if line.starts_with("@@") {
            inside_hunk = true;
            (old_number, new_number) = parse_hunk_start(&line);
            lines.push(DiffLine::Hunk(line));
        } else if !inside_hunk || line.starts_with('\\') {
            lines.push(DiffLine::Meta(line));
        } else if let Some(text) = line.strip_prefix('+') {
            lines.push(DiffLine::Added {
                new_number,
                text: text.to_string(),
            });
            new_number += 1;
        } else if let Some(text) = line.strip_prefix('-') {
            lines.push(DiffLine::Removed {
                old_number,
                text: text.to_string(),
            });
            old_number += 1;
        } else {
            let text = line.strip_prefix(' ').unwrap_or(&line).to_string();
            lines.push(DiffLine::Context {
                old_number,
                new_number,
                text,
            });
            old_number += 1;
            new_number += 1;
        }
    }
    lines
}

/// Pairs each run of removed lines with the run of added lines that follows it.
pub fn build_split_rows(lines: &[DiffLine]) -> Vec<SplitRow> {
    let mut rows = Vec::new();
    let mut removed_run: Vec<DiffCell> = Vec::new();
    let mut added_run: Vec<DiffCell> = Vec::new();

    fn flush(rows: &mut Vec<SplitRow>, removed: &mut Vec<DiffCell>, added: &mut Vec<DiffCell>) {
        let pair_count = removed.len().max(added.len());
        let mut removed_iter = removed.drain(..);
        let mut added_iter = added.drain(..);
        for _ in 0..pair_count {
            rows.push(SplitRow::Pair {
                left: removed_iter.next(),
                right: added_iter.next(),
            });
        }
    }

    for line in lines {
        match line {
            DiffLine::Removed { old_number, text } => {
                if !added_run.is_empty() {
                    flush(&mut rows, &mut removed_run, &mut added_run);
                }
                removed_run.push(DiffCell {
                    number: *old_number,
                    text: text.clone(),
                    kind: CellKind::Removed,
                });
            }
            DiffLine::Added { new_number, text } => added_run.push(DiffCell {
                number: *new_number,
                text: text.clone(),
                kind: CellKind::Added,
            }),
            other => {
                flush(&mut rows, &mut removed_run, &mut added_run);
                match other {
                    DiffLine::Meta(text) => rows.push(SplitRow::Meta(text.clone())),
                    DiffLine::Hunk(text) => rows.push(SplitRow::Hunk(text.clone())),
                    DiffLine::Context {
                        old_number,
                        new_number,
                        text,
                    } => rows.push(SplitRow::Pair {
                        left: Some(DiffCell {
                            number: *old_number,
                            text: text.clone(),
                            kind: CellKind::Context,
                        }),
                        right: Some(DiffCell {
                            number: *new_number,
                            text: text.clone(),
                            kind: CellKind::Context,
                        }),
                    }),
                    DiffLine::Added { .. } | DiffLine::Removed { .. } => {}
                }
            }
        }
    }
    flush(&mut rows, &mut removed_run, &mut added_run);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "diff --git a/f.txt b/f.txt\nindex 1..2 100644\n--- a/f.txt\n+++ b/f.txt\n@@ -10,4 +10,5 @@ fn x\n keep\n-old one\n-old two\n+new one\n+new two\n+new three\n tail\n\\ No newline at end of file\n";

    #[test]
    fn parses_numbers_and_kinds() {
        let lines = parse_unified_diff(SAMPLE);
        assert!(matches!(lines[0], DiffLine::Meta(_)));
        assert!(matches!(lines[4], DiffLine::Hunk(_)));
        assert_eq!(
            lines[5],
            DiffLine::Context {
                old_number: 10,
                new_number: 10,
                text: "keep".into()
            }
        );
        assert_eq!(
            lines[6],
            DiffLine::Removed {
                old_number: 11,
                text: "old one".into()
            }
        );
        assert_eq!(
            lines[9],
            DiffLine::Added {
                new_number: 12,
                text: "new two".into()
            }
        );
        assert_eq!(
            lines[11],
            DiffLine::Context {
                old_number: 13,
                new_number: 14,
                text: "tail".into()
            }
        );
        assert!(matches!(lines[12], DiffLine::Meta(_)));
    }

    #[test]
    fn dashes_inside_a_hunk_are_removed_lines_not_headers() {
        let lines = parse_unified_diff("@@ -1,1 +1,0 @@\n--- not a header\n");
        assert!(matches!(lines[1], DiffLine::Removed { .. }));
    }

    #[test]
    fn split_rows_pair_removed_with_added() {
        let rows = build_split_rows(&parse_unified_diff(SAMPLE));
        // 4 meta + hunk + context + 3 pairs (2 paired, 1 add-only) + context + no-newline meta
        let pairs: Vec<&SplitRow> = rows
            .iter()
            .filter(|row| matches!(row, SplitRow::Pair { .. }))
            .collect();
        assert_eq!(pairs.len(), 5);
        match pairs[1] {
            SplitRow::Pair { left, right } => {
                assert_eq!(left.as_ref().unwrap().text, "old one");
                assert_eq!(right.as_ref().unwrap().text, "new one");
            }
            _ => unreachable!(),
        }
        match pairs[3] {
            SplitRow::Pair { left, right } => {
                assert!(left.is_none());
                assert_eq!(right.as_ref().unwrap().text, "new three");
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn synthetic_untracked_diff_numbers_from_one() {
        let lines = parse_unified_diff("new file: a.txt\n@@ new file @@\n+first\n+second\n");
        assert_eq!(
            lines[3],
            DiffLine::Added {
                new_number: 2,
                text: "second".into()
            }
        );
    }
}
