#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-fallback-boot — boot counting / fallback entry tool.

use fallback_boot as lib;
use std::path::PathBuf;
use std::process::ExitCode;

fn usage() -> ! {
    eprintln!("usage: sigmaos-fallback-boot <cmd> [args]");
    eprintln!("  list [dir]              list BLS entries with boot counters");
    eprintln!("  select [dir]            show which entry would boot now");
    eprintln!("  fail <idx> [dir]        record a failed attempt on entry idx");
    eprintln!("  success <idx> [dir]     clear counter on entry idx");
    eprintln!("  rewrite <file> <l> <d>  rewrite +l-d token in an entry file");
    std::process::exit(2);
}

fn entries_dir(args: &[String], pos: usize) -> PathBuf {
    if let Some(d) = args.get(pos) {
        PathBuf::from(d)
    } else if let Ok(d) = std::env::var("SIGMAOS_BOOT_ENTRIES_DIR") {
        PathBuf::from(d)
    } else {
        PathBuf::from("/efi/loader/entries")
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
    }
    match args[1].as_str() {
        "list" => {
            let dir = entries_dir(&args, 2);
            let entries = lib::load_bls_dir(&dir);
            if entries.is_empty() {
                eprintln!("no entries in {}", dir.display());
                return ExitCode::FAILURE;
            }
            for (i, e) in entries.iter().enumerate() {
                let cnt = e.count.map(|c| c.render()).unwrap_or_else(|| "-".into());
                let elig = if e.eligible() { "" } else { " (exhausted)" };
                println!(
                    "{i}: {} [{}] tries={}{}{}",
                    e.title,
                    cnt,
                    e.count.map(|c| c.tries_done).unwrap_or(0),
                    if e.fallback { " fallback" } else { "" },
                    elig
                );
            }
            ExitCode::SUCCESS
        }
        "select" => {
            let dir = entries_dir(&args, 2);
            let entries = lib::load_bls_dir(&dir);
            match lib::select_boot(&entries) {
                Some(i) => {
                    println!("{}", entries[i].title);
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            }
        }
        "fail" | "success" if args.len() >= 3 => {
            let idx: usize = match args[2].parse() {
                Ok(i) => i,
                Err(_) => usage(),
            };
            let dir = entries_dir(&args, 3);
            let mut entries = lib::load_bls_dir(&dir);
            if idx >= entries.len() {
                eprintln!("no entry at index {idx}");
                return ExitCode::FAILURE;
            }
            if args[1] == "fail" {
                lib::record_failure(&mut entries, idx);
            } else {
                lib::record_success(&mut entries, idx);
            }
            // persist: rewrite the entry file
            let files: Vec<PathBuf> = std::fs::read_dir(&dir)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.path())
                        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("conf"))
                        .collect()
                })
                .unwrap_or_default();
            let mut files = files;
            files.sort();
            if let (Some(e), Some(f)) = (entries.get(idx), files.get(idx)) {
                if let Some(c) = e.count {
                    if let Ok(text) = std::fs::read_to_string(f) {
                        let new = lib::rewrite_count(&text, &c);
                        if let Err(err) = std::fs::write(f, new) {
                            eprintln!("write failed: {err}");
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }
            println!("entry {idx} updated");
            ExitCode::SUCCESS
        }
        "rewrite" if args.len() == 5 => {
            let l: u32 = args[3].parse().unwrap_or_else(|_| usage());
            let d: u32 = args[4].parse().unwrap_or_else(|_| usage());
            let text = match std::fs::read_to_string(&args[2]) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let c = lib::BootCount {
                tries_left: Some(l),
                tries_done: d,
            };
            print!("{}", lib::rewrite_count(&text, &c));
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}
