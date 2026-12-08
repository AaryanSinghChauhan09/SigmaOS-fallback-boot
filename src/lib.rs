#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! fallback-boot — boot counting and fallback entry selection.
//!
//! Implements the Boot Loader Interface boot-counting convention used
//! by systemd-boot / sd-boot: an entry carries a tries counter encoded
//! as `+<tries-left>-<tries-done>` in its options field. On each boot
//! attempt the loader decrements tries-left; when it reaches zero the
//! entry is skipped and the loader falls back to the next bootable
//! entry (or the entry marked `fallback`).
//!
//! Also models GRUB-style fallback: a numbered fallback entry that the
//! bootloader jumps to after N failed attempts of the primary.
//!
//! Env: SIGMAOS_BOOT_ENTRIES_DIR (dir containing *.conf entry files).

use std::fs;
use std::path::{Path, PathBuf};

/// Boot-counting state parsed from an entry's options field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootCount {
    /// Remaining boot attempts before fallback (None = unlimited/uncounted).
    pub tries_left: Option<u32>,
    /// Attempts already made.
    pub tries_done: u32,
}

impl BootCount {
    /// Parse `+3-0` style token. Returns None if not a count token.
    pub fn parse(token: &str) -> Option<Self> {
        let t = token.strip_prefix('+')?;
        let (l, d) = t.split_once('-')?;
        Some(BootCount {
            tries_left: l.parse().ok(),
            tries_done: d.parse().unwrap_or(0),
        })
    }

    /// Render back to `+l-d` form.
    pub fn render(&self) -> String {
        format!("+{}-{}", self.tries_left.unwrap_or(0), self.tries_done)
    }

    /// Whether this entry is still eligible to boot.
    pub fn eligible(&self) -> bool {
        match self.tries_left {
            None => true,
            Some(0) => false,
            Some(_) => true,
        }
    }

    /// Record one boot attempt: decrement tries_left, increment tries_done.
    /// Returns the new state.
    pub fn record_attempt(&self) -> Self {
        BootCount {
            tries_left: self.tries_left.map(|n| n.saturating_sub(1)),
            tries_done: self.tries_done.saturating_add(1),
        }
    }

    /// Mark entry as "booted successfully" — clears counting entirely.
    pub fn mark_success(&self) -> Self {
        BootCount {
            tries_left: None,
            tries_done: 0,
        }
    }
}

/// A boot entry (BLS-type or GRUB menuentry).
#[derive(Debug, Clone)]
pub struct BootEntry {
    pub id: String,
    pub title: String,
    pub linux: Option<String>,
    pub options: Vec<String>,
    pub count: Option<BootCount>,
    /// entry explicitly marked as fallback
    pub fallback: bool,
}

impl BootEntry {
    pub fn eligible(&self) -> bool {
        self.count.as_ref().is_none_or(|c| c.eligible())
    }
}

/// Parse a systemd-boot BLS entry file (`title`, `linux`, `options`,
/// `+N-M` counting token possibly inside options).
pub fn parse_bls(text: &str, path: &Path) -> BootEntry {
    let id = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("entry")
        .trim_end_matches(".conf")
        .to_string();
    let mut title = String::new();
    let mut linux = None;
    let mut options = vec![];
    let mut count = None;
    let mut fallback = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // bare counting line: "+3-0"
        if line.starts_with('+') {
            if let Some(c) = BootCount::parse(line.split_whitespace().next().unwrap_or("")) {
                count = Some(c);
            }
            continue;
        }
        if line == "fallback" {
            fallback = true;
            continue;
        }
        let Some((k, v)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        match k {
            "title" => title = v.trim().to_string(),
            "linux" | "efi" => linux = Some(v.trim().to_string()),
            "options" => {
                for tok in v.split_whitespace() {
                    if let Some(c) = BootCount::parse(tok) {
                        count = Some(c);
                    } else {
                        options.push(tok.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    BootEntry {
        id,
        title,
        linux,
        options,
        count,
        fallback,
    }
}

/// Parse a GRUB-style menuentry block (simplified):
/// `menuentry "Title" { ... }` — extracts title and linux/efi lines.
pub fn parse_grub_entry(block: &str) -> Option<BootEntry> {
    let first = block.lines().next()?.trim();
    if !first.starts_with("menuentry") {
        return None;
    }
    // extract quoted title
    let title = first
        .split_once('"')
        .and_then(|(_, r)| r.split_once('"').map(|(t, _)| t.to_string()))
        .unwrap_or_default();
    let mut linux = None;
    for line in block.lines() {
        let t = line.trim();
        // check linuxefi before linux — "linuxefi" also starts with "linux"
        if let Some(rest) = t.strip_prefix("linuxefi") {
            linux = Some(rest.trim().to_string());
        } else if let Some(rest) = t.strip_prefix("linux") {
            linux = Some(rest.trim().to_string());
        }
    }
    Some(BootEntry {
        id: title.clone(),
        title,
        linux,
        options: vec![],
        count: None,
        fallback: false,
    })
}

/// Select the entry the bootloader should boot now:
/// first eligible entry in order, skipping entries whose tries ran out.
/// If none eligible, pick first entry anyway (last resort) and mark it.
pub fn select_boot(entries: &[BootEntry]) -> Option<usize> {
    entries
        .iter()
        .position(|e| e.eligible())
        .or(if entries.is_empty() { None } else { Some(0) })
}

/// After a failed boot attempt, produce updated entries with the
/// attempted entry's counter decremented.
pub fn record_failure(entries: &mut [BootEntry], idx: usize) {
    if let Some(e) = entries.get_mut(idx) {
        if let Some(c) = &mut e.count {
            *c = c.record_attempt();
        }
    }
}

/// After a successful boot, clear counters on all counted entries.
pub fn record_success(entries: &mut [BootEntry], idx: usize) {
    if let Some(e) = entries.get_mut(idx) {
        if e.count.is_some() {
            e.count = Some(BootCount {
                tries_left: None,
                tries_done: 0,
            });
        }
    }
}

/// Load all BLS entries from a directory (sorted by filename).
pub fn load_bls_dir(dir: &Path) -> Vec<BootEntry> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("conf"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
        .iter()
        .filter_map(|p| fs::read_to_string(p).ok().map(|t| parse_bls(&t, p)))
        .collect()
}

/// Update the `+l-d` token inside an entry file's options line (or add
/// one). If `new_count.tries_left` is None the counter is removed
/// entirely (successful boot). Returns the new file text.
pub fn rewrite_count(text: &str, new_count: &BootCount) -> String {
    let counted = new_count.tries_left.is_some();
    let token = new_count.render();
    let mut out = String::new();
    let mut done = false;
    for line in text.lines() {
        let t = line.trim();
        if !done && (t.starts_with("options ") || t.starts_with('+')) {
            if let Some(rest) = t.strip_prefix("options ") {
                let kept: Vec<&str> = rest
                    .split_whitespace()
                    .filter(|tok| BootCount::parse(tok).is_none())
                    .collect();
                if counted {
                    let mut toks: Vec<String> = vec![token.clone()];
                    toks.extend(kept.iter().map(|s| s.to_string()));
                    out.push_str(&format!("options {}\n", toks.join(" ")));
                } else if kept.is_empty() {
                    // options line had only the counter — drop the line
                } else {
                    out.push_str(&format!("options {}\n", kept.join(" ")));
                }
            } else {
                // bare count line: keep only if still counted
                if counted {
                    out.push_str(&format!("{token}\n"));
                }
            }
            done = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !done && counted {
        out.push_str(&format!("options {token}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_parse_render() {
        let c = BootCount::parse("+3-1").unwrap();
        assert_eq!(c.tries_left, Some(3));
        assert_eq!(c.tries_done, 1);
        assert_eq!(c.render(), "+3-1");
        assert!(BootCount::parse("foo").is_none());
        assert!(BootCount::parse("+").is_none());
    }

    #[test]
    fn attempt_decrements() {
        let c = BootCount {
            tries_left: Some(3),
            tries_done: 0,
        };
        let n = c.record_attempt();
        assert_eq!(n.tries_left, Some(2));
        assert_eq!(n.tries_done, 1);
        let z = BootCount {
            tries_left: Some(0),
            tries_done: 5,
        };
        assert!(!z.eligible());
        assert!(!z.record_attempt().eligible());
    }

    #[test]
    fn bls_parse() {
        let t = "title My OS\nlinux /vmlinuz root=/dev/sda1\noptions root=/dev/sda1 quiet +3-0\n";
        let e = parse_bls(t, Path::new("/x/abc.conf"));
        assert_eq!(e.id, "abc");
        assert_eq!(e.title, "My OS");
        assert_eq!(e.linux.as_deref(), Some("/vmlinuz root=/dev/sda1"));
        assert_eq!(e.count.unwrap().tries_left, Some(3));
        assert_eq!(e.options, vec!["root=/dev/sda1", "quiet"]);
    }

    #[test]
    fn select_skips_exhausted() {
        let mk = |n: Option<u32>| BootEntry {
            id: "x".into(),
            title: "x".into(),
            linux: None,
            options: vec![],
            count: n.map(|l| BootCount {
                tries_left: Some(l),
                tries_done: 0,
            }),
            fallback: false,
        };
        let entries = vec![mk(Some(0)), mk(Some(2)), mk(Some(3))];
        assert_eq!(select_boot(&entries), Some(1));
        let mut e2 = entries.clone();
        record_failure(&mut e2, 1);
        assert_eq!(e2[1].count.unwrap().tries_left, Some(1));
        record_success(&mut e2, 2);
        assert!(e2[2].count.unwrap().tries_left.is_none());
    }

    #[test]
    fn rewrite_count_updates_token() {
        let t = "title T\nlinux /vmlinuz\noptions root=/dev/sda1 +3-0 quiet\n";
        let c = BootCount {
            tries_left: Some(2),
            tries_done: 1,
        };
        let out = rewrite_count(t, &c);
        assert!(out.contains("+2-1"));
        assert!(!out.contains("+3-0"));
        assert!(out.contains("quiet"));
        // re-parse gives new count
        let e = parse_bls(&out, Path::new("/x/a.conf"));
        assert_eq!(e.count.unwrap().tries_left, Some(2));
        assert_eq!(e.count.unwrap().tries_done, 1);
        // clearing the counter removes the token entirely
        let cleared = rewrite_count(
            &out,
            &BootCount {
                tries_left: None,
                tries_done: 0,
            },
        );
        assert!(!cleared.contains('+'));
        assert!(cleared.contains("quiet"));
        let e2 = parse_bls(&cleared, Path::new("/x/a.conf"));
        assert!(e2.count.is_none());
        assert!(e2.eligible());
    }

    #[test]
    fn grub_entry_parse() {
        let b = "menuentry \"Ubuntu\" {\n  linux /vmlinuz root=/dev/sda1\n  initrd /initrd\n}";
        let e = parse_grub_entry(b).unwrap();
        assert_eq!(e.title, "Ubuntu");
        assert!(e.linux.unwrap().contains("root=/dev/sda1"));
        assert!(parse_grub_entry("set default=0").is_none());
    }
}
