//! A console geometry stage's container, until its body is lowered
//! (`VICTORY_GS=1`).
//!
//! The title's `GS_VoxelizeGeneric_*` bodies read their three vertices'
//! attributes out of the vertex stage's LDS ring and write three records into
//! their own (`crates/victory-shader/src/emit/gs_tests.rs` pins the map, and
//! `io`'s `GsRing` reads it off the code). None of that is lowered yet. What
//! this emits is the *stage linkage* the host checks: a geometry shader that
//! declares the console stage's own inputs and outputs (`ISG1`/`OSG1`, the
//! same rows, registers and never-written bytes), takes a triangle, appends
//! three vertices and cuts once — with each vertex's attributes forwarded from
//! that vertex of the input and the rest left at a constant.
//!
//! Signature-wise this is what `rect_list_gs` does for the rectangle stage:
//! `Shader::new(false)` with `geometry = Some(Geometry { max_vertices })` and
//! the rows the neighbouring stages link against. It binds nothing.

use super::bitcode::{Attr, Term};
use super::container::SigElement;
use super::shader::{Geometry, Shader};
use super::HostShader;
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};
use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Program, Reg, Value};
use crate::native::HwStage;

/// Vertices an invocation appends: the console bodies send `GS_OP_EMIT`
/// three times and one `GS_OP_CUT`, which `StageIo::Gs` counts.
const VERTICES: u32 = 3;

/// The geometry shader for a console geometry container: its rows, its `PSV0`
/// geometry state, and three forwarded vertices behind one cut.
pub fn gs_skeleton(container: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(container)?;
    let sig = |fourcc| -> Result<Vec<SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => super::signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let mut inputs = sig(FourCC::ISG1)?;
    let mut outputs = sig(FourCC::OSG1)?;
    if outputs.is_empty() || inputs.is_empty() {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "a geometry stage without inputs or outputs",
        });
    }
    // The rows' never-written byte is what the console body fills: the host
    // writes the same components. (The builder writes `!usage << col`.)
    if let Some(part) = c.part(FourCC::OSG1) {
        for (k, e) in outputs.iter_mut().enumerate() {
            let never = part.data.get(8 + 32 * k + 25).copied().unwrap_or(0xF);
            e.usage = ((!never) & 0xF) >> e.col;
        }
    }
    // A geometry shader's inputs carry the vertex shader's outputs, and both
    // stages declare the same interpolation (`emit_program`'s rule).
    for e in &mut inputs {
        e.interp = match (e.kind, e.comp) {
            (3, _) => 4,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        };
    }
    // The input row each output element forwards, by semantic *and* component
    // type: the majority body's `TEXCOORD0` output is the axis code (uint)
    // while its `TEXCOORD0` input is a float pair, so a name-and-index match
    // alone would store a float into a uint element — which `storeOutput.i32`
    // rejects, and which a validator does reject.
    let forward: Vec<Option<usize>> = outputs
        .iter()
        .map(|o| {
            inputs
                .iter()
                .position(|i| i.name == o.name && i.index == o.index && i.comp == o.comp)
        })
        .collect();
    // (element, kind, component type, first column, columns) of the outputs,
    // and (row, component type, first column, columns) of the inputs: read
    // before `s` borrows itself mutably.
    let outs: Vec<(usize, u8, u8, u8, u8)> = outputs
        .iter()
        .enumerate()
        .map(|(id, e)| (id, e.kind, e.comp, e.col, e.cols))
        .collect();
    let ins: Vec<(usize, u8, u8, u8)> = inputs
        .iter()
        .enumerate()
        .map(|(id, e)| (id, e.comp, e.col, e.cols))
        .collect();

    let mut s = Shader::new(false);
    s.geometry = Some(Geometry {
        max_vertices: VERTICES,
    });
    s.inputs = inputs;
    s.outputs = outputs;
    let b = s.entry;
    let stream = s.m.i8(0);
    for vertex in 0..VERTICES {
        for &(id, kind, comp, col, cols) in &outs {
            for k in 0..cols {
                let column = col + k;
                let mut forwarded = None;
                if let Some(i) = forward[id] {
                    let (_, icomp, icol, icols) = ins[i];
                    if icol <= column && column < icol + icols {
                        forwarded = Some(load(&mut s, i, column - icol, vertex, icomp));
                    }
                }
                // The console writes a projected position, whose w is 1;
                // everything else the skeleton leaves at zero.
                let value = match forwarded {
                    Some(v) => v,
                    None if comp == 9 && kind == 3 && column == 3 => s.m.f32(0x3F80_0000),
                    None if comp == 9 => s.m.f32(0),
                    None => s.m.i32(0),
                };
                let name = if comp == 9 {
                    "storeOutput.f32"
                } else {
                    "storeOutput.i32"
                };
                let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(k), value];
                s.op(b, name, Attr::NoUnwind, s.t.void, 5, &args);
            }
        }
        s.op(b, "emitStream", Attr::NoUnwind, s.t.void, 97, &[stream]);
        // One strip: cut after the last vertex.
        if vertex + 1 == VERTICES {
            s.op(b, "cutStream", Attr::NoUnwind, s.t.void, 98, &[stream]);
        }
    }
    s.m.terminate(b, Term::Ret);
    Ok(HostShader {
        stage: HwStage::Gs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
    })
}

/// Column `col` of input `id` at `vertex`.
fn load(s: &mut Shader, id: usize, col: u8, vertex: u32, comp: u8) -> super::bitcode::V {
    let (name, ty) = if comp == 9 {
        ("loadInput.f32", s.t.f32)
    } else {
        ("loadInput.i32", s.t.i32)
    };
    let args = [
        s.m.i32(id as u32),
        s.m.i32(0),
        s.m.i8(col),
        s.m.i32(vertex),
    ];
    let entry = s.entry;
    s.op(entry, name, Attr::ReadNone, ty, 4, &args)
}

/// Takes the console preamble out of a geometry body's IR, before anything
/// reads it.
///
/// Two things go. The record base comes from a 64-bit pointer in user data
/// (`s_load_dword s0, s[0:1], 0xb8`), which no root parameter of the stage
/// declares, and the fold ([`super::lower`]'s `ds`) never uses its value. And
/// the prologue's EXEC (`s_bfm_b64 exec, s0, 0`, `s_cselect_b64 exec, -1,
/// exec`) is the group's primitive count: on the host one invocation *is* one
/// primitive, so every invocation runs the whole body and nothing is masked —
/// leaving EXEC as it arrives (all lanes) is what that means, and it also
/// keeps the wave comparisons inside the body honest, which an opaque EXEC
/// would not.
///
/// The instructions that read what was dropped lower as missing, and nothing
/// with an effect needs them.
pub fn drop_ring_preamble(p: &mut Program) {
    // The base: `v_mad_u32_u24 base, lit(record), lane, ring`, the record a
    // whole number of three vertices' dwords (0xf0, 0xc0).
    let ring = p.blocks.iter().flat_map(|b| &b.insts).find_map(|inst| {
        if inst.name() != "v_mad_u32_u24" {
            return None;
        }
        let Fields::Valu(v) = &inst.fields else {
            return None;
        };
        match v.src.first() {
            Some(Operand::Literal(r)) if *r > 0 && r % 12 == 0 => {
                v.src.get(2).and_then(|o| match o {
                    Operand::Scalar { code, .. } => inst.read(Reg::S(*code)),
                    _ => None,
                })
            }
            _ => None,
        }
    });
    let mut sites: Vec<(usize, usize)> = Vec::new();
    if let Some(ring) = ring {
        // Walk the ring operand back through the scalar arithmetic to the load.
        let mut seen: Vec<Value> = Vec::new();
        walk(p, ring, 0, &mut sites, &mut seen);
    }
    // The prologue's EXEC: one invocation is one primitive, so all lanes run.
    for (b, block) in p.blocks.iter().enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            if inst
                .writes
                .iter()
                .any(|(r, _)| matches!(r, Reg::S(c) if *c == EXEC || *c == EXEC + 1))
            {
                sites.push((b, i));
            }
        }
    }
    sites.sort_unstable();
    sites.dedup();
    for (b, i) in sites.into_iter().rev() {
        p.blocks[b].insts.remove(i);
    }
}

/// The loads behind `v`: the scalar arithmetic above it, and the memory reads
/// at its leaves.
fn walk(p: &Program, v: Value, depth: u8, sites: &mut Vec<(usize, usize)>, seen: &mut Vec<Value>) {
    if depth == 8 || seen.contains(&v) {
        return;
    }
    seen.push(v);
    let Some((b, i)) = p.blocks.iter().enumerate().find_map(|(b, block)| {
        block
            .insts
            .iter()
            .position(|inst| inst.writes.iter().any(|w| w.1 == v))
            .map(|i| (b, i))
    }) else {
        return; // a register the hardware set up
    };
    let inst = &p.blocks[b].insts[i];
    match &inst.fields {
        Fields::Smem { .. } => sites.push((b, i)),
        Fields::Sop { .. } => {
            for &(_, read) in &inst.reads {
                walk(p, read, depth + 1, sites, seen);
            }
        }
        _ => {}
    }
}
