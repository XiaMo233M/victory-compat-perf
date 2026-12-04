//! `one`: one console program as the translator sees it, for reading a module
//! that came out far smaller than its source.
//!
//! ```text
//! cargo run --release -p victory-shader --example one -- <archive> <name part> \
//!     [--insts 16] [--blocks 12] [--dump-dxil out.dxil]
//! ```
//!
//! Prints the raw code words (so a second decoder can check ours), our decode
//! of the first instructions, the IR's blocks with their exits (the control
//! flow graph the emitter is given), and — with `--dump-dxil` — the module, for
//! `dxc -dumpbin`.

use std::path::{Path, PathBuf};

use victory_game::sgd5;
use victory_shader::native::native_programs;
use victory_shader::{Container, FourCC, emit, gfx10, io, ir, resource, spill, structure};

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
    out
}

fn main() {
    // The census is a per-thread measure; keep it on, quietly (see bloat.rs).
    emit::census::force();
    let mut args = std::env::args().skip(1);
    let (Some(path), Some(part)) = (args.next().map(PathBuf::from), args.next()) else {
        eprintln!("one <archive> <name part> [--insts N] [--blocks N] [--dump-dxil FILE]");
        std::process::exit(2);
    };
    let mut insts = 16;
    let mut blocks = 12;
    let mut dump: Option<PathBuf> = None;
    let mut dumped = 0usize;
    let (mut from, mut to) = (0usize, 0usize);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--insts" => insts = args.next().and_then(|v| v.parse().ok()).unwrap_or(insts),
            "--blocks" => blocks = args.next().and_then(|v| v.parse().ok()).unwrap_or(blocks),
            "--from" => from = args.next().and_then(|v| v.parse().ok()).unwrap_or(from),
            "--to" => to = args.next().and_then(|v| v.parse().ok()).unwrap_or(to),
            "--dump-dxil" => dump = args.next().map(PathBuf::from),
            other => eprintln!("ignoring {other}"),
        }
    }

    for file in files(&path) {
        let Ok(data) = std::fs::read(&file) else {
            continue;
        };
        for record in sgd5::records(&data) {
            let name = record.name.unwrap_or("").to_owned();
            if !name.contains(&part) {
                continue;
            }
            let Some(bytes) = record.unpack() else {
                continue;
            };
            let Ok(c) = Container::parse(&bytes) else {
                continue;
            };
            let Some(part_data) = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) else {
                continue;
            };
            let Ok(programs) = native_programs(part_data.data) else {
                continue;
            };
            {
                let measured = victory_shader::bloat::measure_container(&name, &bytes);
                for p in &measured.programs {
                    println!(
                        "-- {} {} isa={} dxil={} ratio={:.4}",
                        p.name,
                        p.stage,
                        p.isa.total,
                        p.dxil.total,
                        if p.isa.total > 0 { p.dxil.total as f64 / p.isa.total as f64 } else { 0.0 }
                    );
                }
            }
            for native in &programs {
                let code = native.patched_code();
                println!(
                    "\n== {name}  stage={:?} wave{} vgprs={} bytes={} words={}",
                    native.stage,
                    if native.wave64 { 64 } else { 32 },
                    native.vgprs,
                    code.len(),
                    code.len() / 4
                );
                print!("words:");
                for (i, word) in code.chunks_exact(4).take(insts).enumerate() {
                    if i % 8 == 0 {
                        print!("\n  {:04x}:", i * 4);
                    }
                    print!(" {:08x}", u32::from_le_bytes([word[0], word[1], word[2], word[3]]));
                }
                println!();

                match gfx10::decode(&code) {
                    Ok(list) => {
                        println!("decoded {} instructions; the first {insts}:", list.len());
                        for inst in list.iter().take(insts) {
                            println!(
                                "  {:04x} {:?}/{:02x} {:<16} {:08x?}",
                                inst.offset,
                                inst.encoding,
                                inst.opcode,
                                inst.name().unwrap_or("?"),
                                inst.words
                            );
                        }
                    }
                    Err(e) => println!("decode failed: {e}"),
                }

                match ir::build(&code, native.wave64, native.vgprs) {
                    Ok(program) => {
                        let total: usize = program.blocks.iter().map(|b| b.insts.len()).sum();
                        let exports: usize = program.blocks.iter().flat_map(|b| b.insts.iter()).filter(|i| i.name().starts_with("exp")).count();
                        let discards: usize = program.blocks.iter().flat_map(|b| b.insts.iter()).filter(|i| i.name().contains("discard") || i.name().starts_with("v_cmpx")).count();
                        println!(
                            "IR: {} blocks, {} instructions, exports={} (discard/cmp={}); the first {blocks} blocks:",
                            program.blocks.len(),
                            total,
                            exports,
                            discards
                        );
                        let range: Vec<(usize, &ir::Block)> = program.blocks
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| *i < blocks || (*i >= from && *i <= to))
                            .collect();
                        for (index, block) in range {
                            println!(
                                "  block {index:>3} at {:04x}: {} insts, {:?}",
                                block.offset,
                                block.insts.len(),
                                block.exit
                            );
                            for inst in block.insts.iter().take(insts.min(6)) {
                                println!("        {:<16} reads={} writes={}", inst.name(), inst.reads.len(), inst.writes.len());
                            }
                        }
                    }
                    Err(e) => println!("IR failed: {e}"),
                }

                if let Some(out) = &dump {
                    let built = spill::build(native).and_then(|p| {
                        let st = structure::structure(&p)?;
                        let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
                        let io = io::raise(&p, native)?;
                        emit::emit(&c, native, &p, &st, &io, &res)
                    });
                    match built {
                        Ok(shader) => {
                            dumped += 1;
                            let path = out.with_file_name(format!("{}-{dumped}.dxil", out.file_stem().unwrap_or_default().to_string_lossy()));
                            std::fs::write(&path, &shader.dxil).ok();
                            println!("dxil written: {} bytes -> {}", shader.dxil.len(), path.display());
                        }
                        Err(e) => println!("emit failed: {e}"),
                    }
                }
            }
        }
    }
}
