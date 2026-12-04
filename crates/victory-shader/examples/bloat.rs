//! `bloat`: how many DXIL instructions the translator emits for each console
//! (GFX10) instruction, over a shader archive (an offline measure; no game
//! run, no device; the tables of `docs/victory2/translation-bloat.md`).
//!
//! ```text
//! cargo run --release -p victory-shader --example bloat -- <archive or folder> \
//!     [--top 30] [--tsv report.tsv] [--jobs N]
//! ```
//!
//! Every shader container in the path is found the way `victory translate`
//! finds them (`SGD5` records, containers stored as they are), every console
//! program in it goes through the translator's chain, and both sides of it are
//! counted: the instructions of the console program the hardware runs and the
//! instructions of the module we emit.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use victory_game::sgd5;
use victory_shader::bloat::{self, Corpus};
use victory_shader::emit;

fn main() {
    let mut path: Option<PathBuf> = None;
    let mut top = 30;
    let mut tsv: Option<PathBuf> = None;
    let mut causes: Option<PathBuf> = None;
    let mut jobs = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--top" => top = args.next().and_then(|v| v.parse().ok()).unwrap_or(top),
            "--tsv" => tsv = args.next().map(PathBuf::from),
            "--causes" => causes = args.next().map(PathBuf::from),
            "--jobs" => jobs = args.next().and_then(|v| v.parse().ok()).unwrap_or(jobs).max(1),
            "--help" | "-h" => {
                eprintln!("bloat <archive or folder> [--top N] [--tsv FILE] [--causes FILE] [--jobs N]");
                return;
            }
            other => path = Some(PathBuf::from(other)),
        }
    }
    let Some(path) = path else {
        eprintln!("bloat <archive or folder> [--top N] [--tsv FILE] [--causes FILE] [--jobs N]");
        std::process::exit(2);
    };
    if !path.exists() {
        eprintln!("no such path: {}", path.display());
        std::process::exit(2);
    }

    let began = std::time::Instant::now();
    // The census is a per-thread measure: on for this thread (containers
    // stored as they are are measured here) and for each worker below.
    emit::census::force();
    let corpus = Mutex::new(Corpus::default());
    let seen = Mutex::new(HashSet::new());
    for file in files(&path) {
        let Ok(data) = std::fs::read(&file) else {
            continue;
        };
        let label = file.display().to_string();
        // The same shader found twice (two archives holding it, or a container
        // stored as it is inside an `SGD5` file) is measured once.
        let unique = |bytes: &[u8]| {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for &b in bytes {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
            if seen.insert(hash) {
                true
            } else {
                drop(seen);
                corpus.lock().unwrap_or_else(|e| e.into_inner()).duplicates += 1;
                false
            }
        };

        let records: Vec<sgd5::Record<'_>> = sgd5::records(&data).collect();
        for (name, container) in stored(&data) {
            if unique(container) {
                corpus
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .add(&format!("{label} {name}"), container);
            }
        }
        if records.is_empty() {
            eprintln!(
                "{}: {} bytes, no shader container",
                file.display(),
                data.len()
            );
            continue;
        }
        eprintln!(
            "{}: {} bytes, {} shader records",
            file.display(),
            data.len(),
            records.len()
        );
        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        let threads = jobs.min(records.len()).max(1);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    // The census is a per-thread measure: keep it on, quietly.
                    emit::census::force();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(record) = records.get(i) else {
                            break;
                        };
                        let Some(bytes) = record.unpack() else {
                            continue;
                        };
                        let name = record.name.unwrap_or("").to_owned();
                        let measured = bloat::measure_container(&name, &bytes);
                        // (hashed and merged under the locks, translated outside them)
                        let first = {
                            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
                            for &b in &bytes {
                                hash ^= u64::from(b);
                                hash = hash.wrapping_mul(0x0100_0000_01b3);
                            }
                            seen.lock().unwrap_or_else(|e| e.into_inner()).insert(hash)
                        };
                        {
                            let mut corpus = corpus.lock().unwrap_or_else(|e| e.into_inner());
                            if first {
                                corpus.merge(measured);
                            } else {
                                corpus.duplicates += 1;
                            }
                        }
                        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                        if n.is_multiple_of(2000) {
                            eprintln!("  {n} records, {:.0} s", began.elapsed().as_secs_f64());
                        }
                    }
                });
            }
        });
    }

    let corpus = corpus.into_inner().unwrap_or_else(|e| e.into_inner());
    let report = bloat::report(&corpus, top);
    print!("{report}");
    println!(
        "\nmeasured in {:.0} s on {} threads; corpus: {}",
        began.elapsed().as_secs_f64(),
        jobs,
        path.display()
    );
    if !corpus.refused.is_empty() {
        let mut reasons: Vec<(String, usize)> = bloat::refusals(&corpus).into_iter().collect();
        reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        println!("\nrefused programs (not measured), by reason:");
        for (reason, n) in reasons.iter().take(10) {
            println!("  {n:>6}  {reason}");
        }
    }
    if let Some(path) = tsv {
        match write_tsv(&path, &corpus) {
            Ok(()) => println!("\nrows written to {}", path.display()),
            Err(e) => eprintln!("\n{}: {e}", path.display()),
        }
    }
    if let Some(path) = causes {
        match write_causes(&path, &corpus) {
            Ok(()) => println!("cost by console opcode written to {}", path.display()),
            Err(e) => eprintln!("{}: {e}", path.display()),
        }
    }
}

/// One row a console opcode: its instructions and what their lowering
/// emitted, largest excess first.
fn write_causes(path: &Path, corpus: &Corpus) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(out, "opcode\tisa\tdxil\tratio\texcess")?;
    for c in bloat::causes(&corpus.programs) {
        writeln!(
            out,
            "{}\t{}\t{}\t{:.4}\t{}",
            if c.source.is_empty() { "(prologue)" } else { c.source },
            c.isa,
            c.dxil,
            c.ratio(),
            c.excess()
        )?;
    }
    out.flush()
}

/// Every file the path holds (a file is its own list).
fn files(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return vec![path.to_owned()];
    }
    let mut out = Vec::new();
    let mut stack = vec![path.to_owned()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Containers stored as they are in the file (not in an `SGD5` record), by
/// their `DXBC` magic: some titles keep a few beside their records.
fn stored(data: &[u8]) -> Vec<(String, &[u8])> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(found) = find(&data[at..], b"DXBC") {
        let offset = at + found;
        if victory_shader::Container::parse(&data[offset..]).is_ok() {
            out.push((format!("@{offset:#x}"), &data[offset..]));
        }
        at = offset + 4;
    }
    out
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// One row a program: both sides, the ratio, and the DXIL kinds.
fn write_tsv(path: &Path, corpus: &Corpus) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    let kinds: Vec<&'static str> = corpus
        .programs
        .first()
        .map(|p| p.dxil.kinds.keys().copied().collect())
        .unwrap_or_default();
    write!(
        out,
        "name\tstage\twave\thash\tisa_total\tisa_alu\tisa_valu\tisa_sop\tisa_interp\tisa_memory\tisa_smem\tisa_buffer\tisa_image\tisa_ds\tisa_control\tisa_io\tisa_other\tdxil_total\tdxil_alu\tdxil_memory\tdxil_control\tdxil_other\tratio"
    )?;
    for kind in &kinds {
        write!(out, "\tdxil_{kind}")?;
    }
    writeln!(out)?;
    for p in &corpus.programs {
        write!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.4}",
            p.name,
            p.stage,
            if p.wave64 { 64 } else { 32 },
            p.hash,
            p.isa.total,
            p.isa.alu,
            p.isa.valu,
            p.isa.sop,
            p.isa.interp,
            p.isa.memory,
            p.isa.smem,
            p.isa.buffer,
            p.isa.image,
            p.isa.ds,
            p.isa.control,
            p.isa.io,
            p.isa.other,
            p.dxil.total,
            p.dxil.alu,
            p.dxil.memory,
            p.dxil.control,
            p.dxil.other,
            p.ratio()
        )?;
        for kind in &kinds {
            write!(out, "\t{}", p.dxil.kind(kind))?;
        }
        writeln!(out)?;
    }
    out.flush()
}
