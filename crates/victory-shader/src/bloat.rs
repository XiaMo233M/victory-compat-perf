//! Translation bloat: how many DXIL instructions the translator emits for
//! each console (GFX10) instruction (an offline measure, no device; the
//! tables of `docs/victory2/translation-bloat.md`).
//!
//! One [`Program`] is one console program the translator handled, with both
//! sides of it: the instructions of the console program the hardware runs
//! ([`Isa`], counted on [`ir::build`]) and the instructions of the module
//! [`emit`] wrote ([`Dxil`], counted by [`crate::emit::census`]). The ratio
//! of the two is the bloat.
//!
//! `examples/bloat.rs` walks a shader archive and prints the report.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::dxbc::{Container, FourCC};
use crate::emit::census::{Census, KINDS};
use crate::gfx10::Fields;
use crate::native::{HwStage, NativeProgram, native_programs};
use crate::{emit, io, ir, resource, spill, structure};

/// Console instructions, by kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Isa {
    /// Every instruction the console program holds.
    pub total: u32,
    /// Vector and scalar ALU (`valu` + `sop`).
    pub alu: u32,
    /// VOP1/2/C/3/3P, with their SDWA and DPP forms.
    pub valu: u32,
    /// SOP1/2/C/K.
    pub sop: u32,
    /// `v_interp_*`: attribute interpolation.
    pub interp: u32,
    /// Every memory instruction (`smem` + `buffer` + `image` + `ds`).
    pub memory: u32,
    /// `s_load`/`s_store` (scalar memory).
    pub smem: u32,
    /// MUBUF and MTBUF, flat: buffer loads, stores and atomics.
    pub buffer: u32,
    /// `image_*`: texture sampling, reads, writes, atomics.
    pub image: u32,
    /// `ds_*`: LDS.
    pub ds: u32,
    /// Branches: `s_branch`, `s_cbranch_*`, `s_setpc_b64`, `s_swappc_b64`.
    pub control: u32,
    /// `exp`: exports.
    pub io: u32,
    /// Waits, nops, clauses, the program's end, barriers: what schedules or
    /// ends the program rather than computing a value.
    pub other: u32,
    /// The instructions by opcode (`ir::Inst::name`), for the cause table.
    pub by_opcode: std::collections::BTreeMap<&'static str, u32>,
}

impl Isa {
    /// Counts the instructions of a decoded console program.
    pub fn of(p: &ir::Program) -> Isa {
        let mut c = Isa::default();
        for inst in p.blocks.iter().flat_map(|b| &b.insts) {
            c.total += 1;
            match &inst.fields {
                Fields::Valu(_) => {
                    c.alu += 1;
                    c.valu += 1;
                }
                Fields::Sop { .. } => {
                    c.alu += 1;
                    c.sop += 1;
                }
                Fields::Vintrp { .. } => c.interp += 1,
                Fields::Smem { .. } => {
                    c.memory += 1;
                    c.smem += 1;
                }
                Fields::Ds { .. } => {
                    c.memory += 1;
                    c.ds += 1;
                }
                Fields::Buffer { .. } | Fields::Flat { .. } => {
                    c.memory += 1;
                    c.buffer += 1;
                }
                Fields::Image { .. } => {
                    c.memory += 1;
                    c.image += 1;
                }
                Fields::Exp { .. } => c.io += 1,
                Fields::Sopp { .. } if branch(inst.name()) => c.control += 1,
                _ => c.other += 1,
            }
            *c.by_opcode.entry(inst.name()).or_insert(0) += 1;
        }
        c
    }
}

fn branch(name: &str) -> bool {
    name == "s_branch"
        || name.starts_with("s_cbranch")
        || name == "s_setpc_b64"
        || name == "s_swappc_b64"
}

/// DXIL instructions, by kind, from [`crate::emit::census`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dxil {
    /// Every instruction the module holds, block terminators included (the
    /// census counts them as `blocks`, one a block).
    pub total: u32,
    /// Arithmetic, math calls, casts, bitcasts, selects, extracts.
    pub alu: u32,
    /// Loads, stores, atomics, texture operations, handles, address math.
    pub memory: u32,
    /// Block terminators and phis.
    pub control: u32,
    /// Barriers, wave operations, other DXIL calls.
    pub other: u32,
    /// The kinds the report names: the ones that decide the answer.
    pub kinds: BTreeMap<&'static str, u32>,
}

/// The kinds of [`Census::counts`] that are instructions of their own (the
/// rest, `total`, `guard_select`, `clamp`, `loop_counter` and `blocks`, count
/// something already there).
const PRIMARY: [&str; 20] = [
    "arith",
    "math_call",
    "bitcast",
    "cast",
    "select",
    "phi",
    "extract",
    "buffer_load",
    "cbuffer_load",
    "texture_read",
    "lds_load",
    "buffer_store",
    "lds_store",
    "atomic",
    "handle",
    "annotate",
    "dimensions",
    "barrier",
    "wave_op",
    "io_other",
];

impl Dxil {
    /// Reads a module's census.
    pub fn of(c: &Census) -> Dxil {
        let at = |k: &str| c.counts[KINDS.iter().position(|x| *x == k).expect("kind")];
        let sum = |kinds: &[&str]| kinds.iter().map(|k| at(k)).sum::<u32>();
        let kinds = KINDS
            .iter()
            .copied()
            .filter(|k| PRIMARY.contains(k) || matches!(*k, "gep" | "guard_select" | "clamp" | "loop_counter"))
            .map(|k| (k, at(k)))
            .collect();
        Dxil {
            // `blocks` is a terminator a block, an instruction of the module.
            total: at("total") + at("blocks"),
            alu: sum(&["arith", "math_call", "bitcast", "cast", "select", "extract"]),
            memory: sum(&[
                "buffer_load",
                "cbuffer_load",
                "texture_read",
                "lds_load",
                "buffer_store",
                "lds_store",
                "atomic",
                "handle",
                "annotate",
                "dimensions",
                "gep",
            ]),
            control: at("phi") + at("blocks"),
            other: sum(&["barrier", "wave_op", "io_other"]),
            kinds,
        }
    }

    /// One kind's count (`0` for a kind this report does not name).
    pub fn kind(&self, k: &str) -> u32 {
        self.kinds.get(k).copied().unwrap_or(0)
    }
}

/// One console program the translator handled, with both sides.
#[derive(Debug, Clone)]
pub struct Program {
    /// The title's name for the shader, or the container's offset.
    pub name: String,
    /// `vs`, `ps`, `cs`, `ms`, `gs`, `ls`, `hs`, `es`.
    pub stage: &'static str,
    /// Whether the console runs the program with 64-lane waves.
    pub wave64: bool,
    /// The container's digest as hex: the shader hash crash reports name.
    pub hash: String,
    pub isa: Isa,
    pub dxil: Dxil,
    /// The instructions the module emitted while lowering each console
    /// opcode (`emit::census::Census::by_source`); `""` is what the program's
    /// own prologue and epilogue emitted.
    pub by_source: std::collections::BTreeMap<&'static str, u32>,
}

impl Program {
    /// DXIL instructions a console instruction.
    pub fn ratio(&self) -> f64 {
        self.dxil.total as f64 / self.isa.total as f64
    }
}

/// What a walk of an archive measured.
#[derive(Debug, Default)]
pub struct Corpus {
    /// Every program measured, in the order the archive holds them.
    pub programs: Vec<Program>,
    /// Containers whose programs were all refused, with the reason.
    pub refused: Vec<(String, String)>,
    /// Containers found (`native_programs` read at least one program).
    pub containers: u32,
    /// Containers without a console program (`DXIL`/`ACCC` part missing, or
    /// no native program in it).
    pub without_native: u32,
    /// Containers already seen (the same shader in another archive).
    pub duplicates: u32,
}

impl Corpus {
    /// Measures every console program of `container`. `name` is the title's
    /// name for it, empty when the archive does not say.
    pub fn add(&mut self, name: &str, container: &[u8]) {
        self.merge(measure_container(name, container));
    }

    /// Adds what [`measure_container`] found (so a caller measures outside
    /// whatever lock its corpus sits behind).
    pub fn merge(&mut self, m: Measured) {
        self.programs.extend(m.programs);
        self.refused.extend(m.refused);
        self.containers += u32::from(m.container);
        self.without_native += u32::from(m.without_native);
    }
}

/// What one container measured.
#[derive(Debug, Default)]
pub struct Measured {
    pub programs: Vec<Program>,
    pub refused: Vec<(String, String)>,
    /// Whether the container held a console program at all.
    pub container: bool,
    /// Whether it held none (no `DXIL`/`ACCC` part, or no native program).
    pub without_native: bool,
}

/// Measures every console program of `container` (outside any lock).
pub fn measure_container(name: &str, container: &[u8]) -> Measured {
    let mut out = Measured::default();
    let c = match Container::parse(container) {
        Ok(c) => c,
        // Found by its magic but not a container: not a shader at all.
        Err(_) => {
            out.without_native = true;
            return out;
        }
    };
    let part = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(p) => p,
        None => {
            out.without_native = true;
            return out;
        }
    };
    let programs = match native_programs(part.data) {
        Ok(p) => p,
        Err(e) => {
            out.without_native = true;
            out.refused.push((name.to_owned(), e.to_string()));
            return out;
        }
    };
    if programs.is_empty() {
        out.without_native = true;
        return out;
    }
    out.container = true;
    let hash = digest(&c);
    for native in &programs {
        match measure(&c, native) {
            Ok(m) => out.programs.push(Program {
                name: label(name, native),
                stage: stage(native.stage),
                wave64: native.wave64,
                hash: hash.clone(),
                isa: m.isa,
                dxil: m.dxil,
                by_source: m.by_source,
            }),
            Err(e) => out
                .refused
                .push((format!("{} {}", label(name, native), stage(native.stage)), e)),
        }
    }
    out
}

fn label(name: &str, native: &NativeProgram) -> String {
    if name.is_empty() {
        stage(native.stage).to_owned()
    } else {
        name.to_owned()
    }
}

/// The container's digest, or a hash of its bytes when the title left the
/// digest empty.
fn digest(c: &Container<'_>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut seed = |b: u8| {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    };
    if c.digest.iter().any(|&b| b != 0) {
        for &b in &c.digest {
            seed(b);
        }
    } else {
        for part in &c.parts {
            for &b in &part.data[..part.data.len().min(4096)] {
                seed(b);
            }
        }
    }
    format!("{h:016x}")
}

fn stage(s: HwStage) -> &'static str {
    match s {
        HwStage::Ls => "ls",
        HwStage::Hs => "hs",
        HwStage::Es => "es",
        HwStage::Gs => "gs",
        HwStage::Vs => "vs",
        HwStage::Ps => "ps",
        HwStage::Ms => "ms",
        HwStage::Cs => "cs",
    }
}

/// The console program's instructions and the module's: the same chain
/// [`emit::translate`] runs, one program at a time.
fn measure(c: &Container<'_>, native: &NativeProgram) -> Result<Measured2, String> {
    let source = ir::build(&native.patched_code(), native.wave64, native.vgprs).map_err(|e| e.to_string())?;
    let isa = Isa::of(&source);
    let mut p = spill::build(native).map_err(|e| e.to_string())?;
    if native.stage == HwStage::Gs && emit::gs_enabled() {
        emit::drop_ring_preamble(&mut p);
    }
    let st = structure::structure(&p).map_err(|e| e.to_string())?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).map_err(|e| e.to_string())?;
    let io = io::raise(&p, native).map_err(|e| e.to_string())?;
    let shader = emit::emit(c, native, &p, &st, &io, &res).map_err(|e| e.to_string())?;
    let census = emit::census::take(&shader.dxil).ok_or("the module was not measured")?;
    Ok(Measured2 {
        isa,
        dxil: Dxil::of(&census),
        by_source: census.by_source,
    })
}

/// The two sides of one program, as [`measure`] returns them.
struct Measured2 {
    isa: Isa,
    dxil: Dxil,
    by_source: std::collections::BTreeMap<&'static str, u32>,
}

/// A container or program that stopped the translator, by reason.
pub fn refusals(corpus: &Corpus) -> BTreeMap<String, usize> {
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    for (_, reason) in &corpus.refused {
        *out.entry(reason.clone()).or_default() += 1;
    }
    out
}

/// One category of both sides: console instructions and DXIL instructions.
#[derive(Debug, Clone, Copy, Default)]
pub struct Category {
    pub isa: u64,
    pub dxil: u64,
}

impl Category {
    pub fn ratio(&self) -> f64 {
        self.dxil as f64 / self.isa as f64
    }
}

/// The whole corpus, summarised.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub programs: usize,
    pub isa_total: u64,
    pub dxil_total: u64,
    pub min: f64,
    pub median: f64,
    pub p90: f64,
    pub max: f64,
    pub mean: f64,
    /// ALU, memory and sampling, control flow, other.
    pub categories: [Category; 4],
}

/// The names of [`Summary::categories`].
pub const CATEGORIES: [&str; 4] = ["ALU", "memory/sampling", "control flow", "other"];

impl Summary {
    pub fn of(programs: &[Program]) -> Summary {
        let mut out = Summary {
            programs: programs.len(),
            ..Summary::default()
        };
        let mut ratios: Vec<f64> = Vec::with_capacity(programs.len());
        for p in programs {
            out.isa_total += u64::from(p.isa.total);
            out.dxil_total += u64::from(p.dxil.total);
            ratios.push(p.ratio());
            let c = &mut out.categories;
            c[0].isa += u64::from(p.isa.alu);
            c[0].dxil += u64::from(p.dxil.alu);
            c[1].isa += u64::from(p.isa.memory);
            c[1].dxil += u64::from(p.dxil.memory);
            c[2].isa += u64::from(p.isa.control);
            c[2].dxil += u64::from(p.dxil.control);
            c[3].isa += u64::from(
                p.isa.total - p.isa.alu - p.isa.memory - p.isa.control,
            );
            c[3].dxil += u64::from(p.dxil.total - p.dxil.alu - p.dxil.memory - p.dxil.control);
        }
        if ratios.is_empty() {
            return out;
        }
        ratios.sort_by(f64::total_cmp);
        out.min = ratios[0];
        out.max = ratios[ratios.len() - 1];
        out.median = percentile(&ratios, 0.50);
        out.p90 = percentile(&ratios, 0.90);
        out.mean = ratios.iter().sum::<f64>() / ratios.len() as f64;
        out
    }

    /// DXIL instructions a console instruction over the whole corpus (the
    /// program-weighted answer, rather than the per-program median).
    pub fn ratio(&self) -> f64 {
        self.dxil_total as f64 / self.isa_total as f64
    }
}

/// Nearest-rank percentile of an ascending list.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (p * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.min(sorted.len()) - 1]
}

/// The `n` programs with the most bloat.
pub fn worst(programs: &[Program], n: usize) -> Vec<&Program> {
    let mut out: Vec<&Program> = programs.iter().collect();
    out.sort_by(|a, b| b.ratio().total_cmp(&a.ratio()).then_with(|| a.name.cmp(&b.name)));
    out.truncate(n);
    out
}

/// Programs by stage: `(stage, summary)`.
pub fn by_stage(programs: &[Program]) -> Vec<(&'static str, Summary)> {
    let mut out = Vec::new();
    for st in ["vs", "ps", "cs", "ms", "gs", "ls", "hs", "es"] {
        let some: Vec<Program> = programs.iter().filter(|p| p.stage == st).cloned().collect();
        if !some.is_empty() {
            out.push((st, Summary::of(&some)));
        }
    }
    out
}

/// What one console opcode's lowering costs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cause {
    /// The console opcode (`ir::Inst::name`); `""` is the program's own
    /// prologue and epilogue, which no console instruction asked for.
    pub source: &'static str,
    /// The console instructions of that opcode in the corpus.
    pub isa: u64,
    /// What their lowering emitted.
    pub dxil: u64,
}

impl Cause {
    /// DXIL instructions beyond the console's own (negative when the
    /// lowering emits less than the console program has).
    pub fn excess(&self) -> i64 {
        self.dxil as i64 - self.isa as i64
    }

    pub fn ratio(&self) -> f64 {
        self.dxil as f64 / (self.isa.max(1)) as f64
    }
}

/// The corpus by console opcode, the largest excess first.
pub fn causes(programs: &[Program]) -> Vec<Cause> {
    let mut out: BTreeMap<&'static str, Cause> = BTreeMap::new();
    for p in programs {
        for (&op, &n) in &p.isa.by_opcode {
            let c = out.entry(op).or_insert(Cause {
                source: op,
                ..Cause::default()
            });
            c.isa += u64::from(n);
        }
        for (&op, &n) in &p.by_source {
            let c = out.entry(op).or_insert(Cause {
                source: op,
                ..Cause::default()
            });
            c.dxil += u64::from(n);
        }
    }
    let mut out: Vec<Cause> = out.into_iter().map(|(_, c)| c).collect();
    out.sort_by(|a, b| b.excess().cmp(&a.excess()).then_with(|| a.source.cmp(b.source)));
    out
}

/// The report `examples/bloat.rs` prints.
pub fn report(corpus: &Corpus, top: usize) -> String {
    let mut s = String::new();
    let sum = Summary::of(&corpus.programs);
    let _ = writeln!(
        s,
        "translation bloat: DXIL instructions per console (GFX10) instruction"
    );
    let _ = writeln!(
        s,
        "containers   {} with a console program, {} without, {} duplicates; {} programs measured, {} refused",
        corpus.containers,
        corpus.without_native,
        corpus.duplicates,
        sum.programs,
        corpus.refused.len()
    );
    let _ = writeln!(s);

    // 1. the worst programs
    let _ = writeln!(s, "1. Worst {top} programs by DXIL/ISA instruction ratio");
    let _ = writeln!(
        s,
        "  {:>3}  {:<48} {:>4} {:>4} {:>7} {:>8} {:>7}",
        "#", "program (title's name, or container offset)", "stage", "wave", "ISA", "DXIL", "ratio"
    );
    for (i, p) in worst(&corpus.programs, top).iter().enumerate() {
        let mut name: String = p.name.chars().take(48).collect();
        if name.len() < p.name.len() {
            name.truncate(45);
            name.push_str("...");
        }
        let _ = writeln!(
            s,
            "  {:>3}  {:<48} {:>4} {:>4} {:>7} {:>8} {:>7.2}",
            i + 1,
            name,
            p.stage,
            if p.wave64 { 64 } else { 32 },
            p.isa.total,
            p.dxil.total,
            p.ratio()
        );
    }
    let _ = writeln!(s);

    // 2. the distribution
    let _ = writeln!(s, "2. Per-program ratio distribution");
    let _ = writeln!(
        s,
        "  n={}  min {:.2}  median {:.2}  p90 {:.2}  max {:.2}  mean {:.2}",
        sum.programs, sum.min, sum.median, sum.p90, sum.max, sum.mean
    );
    let _ = writeln!(
        s,
        "  corpus totals: ISA {} instructions, DXIL {} instructions, DXIL/ISA {:.2}",
        sum.isa_total,
        sum.dxil_total,
        sum.ratio()
    );
    let _ = writeln!(s);

    // 3. the categories
    let _ = writeln!(s, "3. Where the instructions go (whole corpus)");
    let _ = writeln!(
        s,
        "  {:<16} {:>12} {:>7} {:>12} {:>7} {:>9}",
        "category", "ISA", "share", "DXIL", "share", "DXIL/ISA"
    );
    for (i, name) in CATEGORIES.iter().enumerate() {
        let c = sum.categories[i];
        let _ = writeln!(
            s,
            "  {:<16} {:>12} {:>6.1}% {:>12} {:>6.1}% {:>9.2}",
            name,
            c.isa,
            100.0 * c.isa as f64 / sum.isa_total.max(1) as f64,
            c.dxil,
            100.0 * c.dxil as f64 / sum.dxil_total.max(1) as f64,
            c.ratio()
        );
    }
    let isa_all: u64 = sum.categories.iter().map(|c| c.isa).sum();
    let dxil_all: u64 = sum.categories.iter().map(|c| c.dxil).sum();
    let _ = writeln!(
        s,
        "  {:<16} {:>12} {:>7} {:>12} {:>7} {:>9.2}",
        "total",
        isa_all,
        "100.0%",
        dxil_all,
        "100.0%",
        dxil_all as f64 / isa_all as f64
    );
    let _ = writeln!(s);

    // 4. the DXIL kinds, by count
    let _ = writeln!(s, "4. DXIL instructions by kind (whole corpus), largest first");
    let mut kinds: BTreeMap<&'static str, u64> = BTreeMap::new();
    for p in &corpus.programs {
        for (k, n) in &p.dxil.kinds {
            *kinds.entry(k).or_default() += u64::from(*n);
        }
    }
    let mut kinds: Vec<(&'static str, u64)> = kinds.into_iter().collect();
    kinds.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    for (k, n) in &kinds {
        let _ = writeln!(
            s,
            "  {:<16} {:>12} {:>6.1}%",
            k,
            n,
            100.0 * *n as f64 / dxil_all.max(1) as f64
        );
    }
    let _ = writeln!(s);

    // 5. by stage
    let _ = writeln!(s, "5. By stage");
    let _ = writeln!(
        s,
        "  {:<6} {:>9} {:>9} {:>9} {:>8} {:>8} {:>8}",
        "stage", "programs", "ISA", "DXIL", "ratio", "median", "p90"
    );
    for (st, sum) in by_stage(&corpus.programs) {
        let _ = writeln!(
            s,
            "  {:<6} {:>9} {:>9} {:>9} {:>8.2} {:>8.2} {:>8.2}",
            st,
            sum.programs,
            sum.isa_total,
            sum.dxil_total,
            sum.ratio(),
            sum.median,
            sum.p90
        );
    }
    let _ = writeln!(s);

    // 6. what each console opcode costs
    let causes = causes(&corpus.programs);
    let excess: i64 = causes.iter().map(|c| c.excess().max(0)).sum();
    let _ = writeln!(
        s,
        "6. What each console opcode costs (largest excess first; \"\" is a program's own prologue and epilogue)"
    );
    let _ = writeln!(
        s,
        "  {:<30} {:>12} {:>12} {:>9} {:>12} {:>7}",
        "console opcode", "ISA", "DXIL", "per instr", "excess", "share"
    );
    for c in causes.iter().filter(|c| c.excess() > 0).take(32) {
        let name = if c.source.is_empty() { "(prologue)" } else { c.source };
        let _ = writeln!(
            s,
            "  {:<30} {:>12} {:>12} {:>9.2} {:>12} {:>6.1}%",
            name,
            c.isa,
            c.dxil,
            c.ratio(),
            c.excess(),
            100.0 * c.excess() as f64 / excess.max(1) as f64
        );
    }
    let (fold, grows) = causes.iter().fold((0i64, 0i64), |(f, g), c| match c.excess() {
        e if e < 0 => (f + -e, g),
        e => (f, g + e),
    });
    let _ = writeln!(
        s,
        "  {:<30} {:>12} {:>12} {:>9} {:>12} {:>7}",
        "every opcode", sum.isa_total, sum.dxil_total, "", sum.dxil_total as i64 - sum.isa_total as i64, "100.0%"
    );
    let _ = writeln!(
        s,
        "  the lowering emits less than the console has for {} opcodes (-{fold} instructions); the rest grow by {grows}",
        causes.iter().filter(|c| c.excess() < 0).count()
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn census(counts: &[(&str, u32)]) -> Census {
        let mut c = Census::default();
        for (k, n) in counts {
            c.counts[KINDS.iter().position(|x| x == k).expect("kind")] = *n;
        }
        c
    }

    #[test]
    fn the_percentiles_are_nearest_rank() {
        let sorted = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(percentile(&sorted, 0.0), 1.0);
        assert_eq!(percentile(&sorted, 0.5), 2.0);
        assert_eq!(percentile(&sorted, 0.9), 4.0);
        assert_eq!(percentile(&sorted, 1.0), 4.0);
        assert_eq!(percentile(&[], 0.5), 0.0);
    }

    #[test]
    fn a_module_totals_its_instructions_and_its_terminators() {
        // total counts the instructions of the blocks, `blocks` the one
        // terminator each of them ends with: the disassembly has both.
        let d = Dxil::of(&census(&[
            ("total", 5),
            ("arith", 2),
            ("buffer_load", 1),
            ("phi", 1),
            ("blocks", 2),
            ("guard_select", 1),
        ]));
        assert_eq!(d.total, 7);
        assert_eq!(d.alu, 2);
        assert_eq!(d.memory, 1);
        assert_eq!(d.control, 3, "one phi and two terminators");
        assert_eq!(d.other, 0);
        assert_eq!(d.kind("guard_select"), 1);
    }

    #[test]
    fn the_categories_add_up_to_both_sides() {
        let program = |isa: Isa, dxil: Dxil| Program {
            name: "p".to_owned(),
            stage: "ps",
            wave64: true,
            hash: "0".repeat(16),
            isa,
            dxil,
            by_source: BTreeMap::new(),
        };
        let isa = Isa {
            total: 10,
            alu: 6,
            valu: 6,
            memory: 2,
            buffer: 2,
            control: 1,
            io: 1,
            ..Isa::default()
        };
        let dxil = Dxil::of(&census(&[("total", 20), ("arith", 12), ("buffer_load", 4), ("phi", 2), ("blocks", 1)]));
        let sum = Summary::of(&[program(isa.clone(), dxil.clone()), program(isa, dxil)]);
        assert_eq!(sum.isa_total, 20);
        assert_eq!(sum.dxil_total, 2 * 21);
        assert_eq!(sum.categories[0].isa, 12);
        assert_eq!(sum.categories[1].isa, 4);
        assert_eq!(sum.categories[2].isa, 2);
        assert_eq!(sum.categories[3].isa, 2, "the export and the end");
        let isa_all: u64 = sum.categories.iter().map(|c| c.isa).sum();
        assert_eq!(isa_all, sum.isa_total);
        assert!((sum.ratio() - 2.1).abs() < 1e-9);
    }

    #[test]
    fn the_worst_are_the_largest_ratio_first() {
        let p = |name: &'static str, ratio: f64| Program {
            name: name.to_owned(),
            stage: "ps",
            wave64: false,
            hash: "0".repeat(16),
            isa: Isa { total: 100, ..Isa::default() },
            dxil: Dxil { total: (100.0 * ratio) as u32, ..Dxil::default() },
            by_source: BTreeMap::new(),
        };
        let programs = [p("a", 2.0), p("b", 4.0), p("c", 3.0)];
        let worst = worst(&programs, 2);
        assert_eq!(worst[0].name, "b");
        assert_eq!(worst[1].name, "c");
    }
}
