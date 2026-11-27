//! The interface of the voxeliser geometry shader (`GS_VoxelizeGeneric_*`),
//! pinned without game data.
//!
//! The title's 195 containers of that name hold two bodies: 190 of 145
//! instructions that declare `SV_Position` and `TEXCOORD0` as inputs and
//! forward the input's `TEXCOORD0` to `TEXCOORD2`, and 5 of 139 that declare
//! `SV_Position` only and forward nothing. Both write three vertices and one
//! cut from a triangle, with no branch, out of a hardware-initialised
//! prologue. Every vertex's record goes to LDS with `ds_write2_b32` against
//! one base register and *literal* dword offsets:
//!
//! ```text
//! v_mad_u32_u24 <base>, lit(0x00f0 | 0x00c0), v2, s0    ; lane * record + ring
//! ds_write2_b32 <base>, v_a, v_b offset0:<d> offset1:<e>
//! s_sendmsg sendmsg(MSG_GS, GS_OP_EMIT, 0)              ; one per vertex
//! s_sendmsg sendmsg(MSG_GS, GS_OP_CUT, 0)               ; once, after the third
//! ```
//!
//! The record is the output signature's registers, four dwords each
//! (`record = 3 vertices x 4 dwords x OSG1 rows`: 0xf0 for five rows, 0xc0
//! for four), so dword `d` is column `d % 4` of the element at register
//! `d / 4`. `ds_write2_b32`'s `offset0`/`offset1` fields are in units of
//! four bytes: no other unit puts the writes on the declared components
//! (offset 10 would land on dword 2, half of `SV_Position.z`'s register).
//!
//! Coverage both ways comes out of what the container declares: `OSG1`'s
//! mask is the components an element occupies and its second byte the ones
//! the shader never writes, so the declared-and-written set is exact, and
//! the writes match it exactly. The dwords neither written nor declared
//! (5-7, 14-15 and 19 of a record of five rows) are outside every element,
//! which DXIL allows: a component outside a row's mask is not part of the
//! signature. The consuming `PS_VoxelizeVisiblity_*` reads exactly the
//! components the bodies write, at the same registers and masks.
//!
//! A producer for a body is what the body's *reads* demand: `ds_read2_b32`
//! takes dword offsets too, `ds_read_b32` a byte offset. Both bodies read
//! `SV_Position`'s x, y and z from dwords 0-2 of the vertex's item
//! (`offset1:1` and byte offset 8). The majority body also reads dwords 4
//! and 5 (`offset0:4 offset1:5`) and copies them to `TEXCOORD2`, the
//! input's `TEXCOORD0`. So the producer's item must hold dwords 0-2 and,
//! for that body, 4-5, and its own signature must declare those dwords
//! written: the 6-dword producer (`lit(32)` per lane, `SV_Position` then
//! `TEXCOORD0`) does; the 4-dword one (`lit(16)` per lane, `SV_Position`
//! alone) does not. No console container records which producer a body ran
//! with; the host sees both stages at pipeline creation.

use super::container::{self, Psv, SigElement};
use crate::dxbc::FourCC;
use crate::Container;

/// One `ISG1`/`OSG1` row: `usage` is the component mask the stage reads
/// (inputs) or writes (outputs), relative to `col`.
fn element(
    name: &str,
    index: u32,
    kind: u8,
    comp: u8,
    row: u32,
    col: u8,
    cols: u8,
    usage: u8,
) -> SigElement {
    SigElement {
        name: name.into(),
        index,
        kind,
        comp,
        interp: 0,
        row: Some(row),
        col,
        cols,
        usage,
        half: false,
    }
}

/// `SV_Position`: system value, four float components, `usage` of them read
/// or written.
fn position(usage: u8) -> SigElement {
    element("SV_Position", 0, 3, 9, 0, 0, 4, usage)
}

/// The majority body's inputs: `SV_Position` (x, y and z read) and
/// `TEXCOORD0` (x and y read).
fn majority_inputs() -> Vec<SigElement> {
    vec![position(0b0111), element("TEXCOORD", 0, 0, 9, 1, 0, 2, 0b11)]
}

/// The majority body's outputs: five registers, `TEXCOORD0` a lone uint and
/// `TEXCOORD2` two floats.
fn majority_outputs() -> Vec<SigElement> {
    vec![
        position(0b1111),
        element("TEXCOORD", 0, 0, 5, 1, 0, 1, 0b1),
        element("TEXCOORD", 1, 0, 9, 2, 0, 4, 0b1111),
        element("TEXCOORD", 2, 0, 9, 3, 0, 2, 0b11),
        element("TEXCOORD", 3, 0, 9, 4, 0, 3, 0b111),
    ]
}

/// The minority body's inputs: `SV_Position` alone.
fn minority_inputs() -> Vec<SigElement> {
    vec![position(0b0111)]
}

/// The minority body's outputs: four registers, the face normal in
/// `TEXCOORD3` at register 3 (there is no forwarded `TEXCOORD2`).
fn minority_outputs() -> Vec<SigElement> {
    vec![
        position(0b1111),
        element("TEXCOORD", 0, 0, 5, 1, 0, 1, 0b1),
        element("TEXCOORD", 1, 0, 9, 2, 0, 4, 0b1111),
        element("TEXCOORD", 3, 0, 9, 3, 0, 3, 0b111),
    ]
}

/// Every `ds_write2_b32` of the majority body that fills the ring record, in
/// program order: the instruction's first word (whose low two bytes are
/// `offset0` and `offset1`), then the two dwords it writes.
const MAJORITY_RING: [(u32, u8, u8); 21] = [
    (0xD838_0B0A, 10, 11),
    (0xD838_0908, 8, 9),
    (0xD838_0D0C, 12, 13),
    (0xD838_1110, 16, 17),
    (0xD838_0100, 0, 1),
    (0xD838_0302, 2, 3),
    (0xD838_1204, 4, 18),
    // The first vertex is complete; the hardware takes it here.
    (0xD838_2524, 36, 37),
    (0xD838_1514, 20, 21),
    (0xD838_1716, 22, 23),
    (0xD838_2120, 32, 33),
    (0xD838_1D1C, 28, 29),
    (0xD838_1F1E, 30, 31),
    (0xD838_2618, 24, 38),
    (0xD838_3938, 56, 57),
    (0xD838_2928, 40, 41),
    (0xD838_2B2A, 42, 43),
    (0xD838_3534, 52, 53),
    (0xD838_3130, 48, 49),
    (0xD838_3332, 50, 51),
    (0xD838_3A2C, 44, 58),
];

/// The same for the minority body: 18 writes, twelve dwords a vertex (the
/// forwarded pair is absent).
const MINORITY_RING: [(u32, u8, u8); 18] = [
    (0xD838_0100, 0, 1),
    (0xD838_0302, 2, 3),
    (0xD838_0908, 8, 9),
    (0xD838_0B0A, 10, 11),
    (0xD838_0D0C, 12, 13),
    (0xD838_0E04, 4, 14),
    // The first vertex is complete; the hardware takes it here.
    (0xD838_1312, 18, 19),
    (0xD838_1110, 16, 17),
    (0xD838_1B1A, 26, 27),
    (0xD838_1918, 24, 25),
    (0xD838_1D1C, 28, 29),
    (0xD838_1E14, 20, 30),
    (0xD838_2322, 34, 35),
    (0xD838_2120, 32, 33),
    (0xD838_2B2A, 42, 43),
    (0xD838_2928, 40, 41),
    (0xD838_2D2C, 44, 45),
    (0xD838_2E24, 36, 46),
];

/// The dwords of one vertex's record each body writes, as `(dword, what)`:
/// the register is `dword / 4` (a row of the output signature), the column
/// `dword % 4`. Dwords not listed are outside every declared mask. The
/// bodies write all three vertices the same way, which is why the offsets
/// above come in threes.
const MAJORITY_VALUES: [(u8, &str); 14] = [
    (0, "SV_Position.x"),
    (1, "SV_Position.y"),
    (2, "SV_Position.z, projected"),
    (3, "SV_Position.w, 1.0"),
    (4, "TEXCOORD0.x, the axis code (uint)"),
    (8, "TEXCOORD1.x, -1"),
    (9, "TEXCOORD1.y, -1"),
    (10, "TEXCOORD1.z, 1"),
    (11, "TEXCOORD1.w, 1"),
    (12, "TEXCOORD2.x, the input vertex's TEXCOORD0.x"),
    (13, "TEXCOORD2.y, the input vertex's TEXCOORD0.y"),
    (16, "TEXCOORD3.x, the face normal's x"),
    (17, "TEXCOORD3.y, the face normal's y"),
    (18, "TEXCOORD3.z, the face normal's z"),
];

const MINORITY_VALUES: [(u8, &str); 12] = [
    (0, "SV_Position.x"),
    (1, "SV_Position.y"),
    (2, "SV_Position.z, projected"),
    (3, "SV_Position.w, 1.0"),
    (4, "TEXCOORD0.x, the axis code (uint)"),
    (8, "TEXCOORD1.x, -1"),
    (9, "TEXCOORD1.y, -1"),
    (10, "TEXCOORD1.z, 1"),
    (11, "TEXCOORD1.w, 1"),
    (12, "TEXCOORD3.x, the face normal's x"),
    (13, "TEXCOORD3.y, the face normal's y"),
    (14, "TEXCOORD3.z, the face normal's z"),
];

/// The dwords of a vertex's item each body reads out of LDS; the producer's
/// item must hold every one of them.
const MAJORITY_READS: [u8; 5] = [0, 1, 2, 4, 5];
const MINORITY_READS: [u8; 3] = [0, 1, 2];

/// The ring record a body lays out for its lane: three vertices of four
/// dwords per output row — the literal of the `v_mad_u32_u24` that makes the
/// base (0xf0 for five rows, 0xc0 for four).
const MAJORITY_RECORD: u32 = 0xf0;
const MINORITY_RECORD: u32 = 0xc0;

/// Dwords a body's ring record holds per vertex: four per output register,
/// which is what `lit(0xf0)` and `lit(0xc0)` per lane come to.
const MAJORITY_VERTEX: u8 = 20;
const MINORITY_VERTEX: u8 = 16;

/// A container of the shape the title ships: `ISG1`, `OSG1`, and the `PSV0`
/// of a geometry stage that writes three vertices of a triangle strip.
fn gs_container(inputs: &[SigElement], outputs: &[SigElement]) -> Vec<u8> {
    let isg1 = container::signature(inputs, true);
    let osg1 = container::signature(outputs, false);
    let psv0 = container::psv(&Psv {
        stage: 2,
        flag: true,
        inputs,
        outputs,
        prims: &[],
        mesh: None,
        geometry: Some(3),
        bindings: &[],
        threads: [0; 3],
        wave_size: None,
    });
    crate::dxbc::build(&[
        (FourCC::SFI0, &[0; 8]),
        (FourCC::ISG1, &isg1),
        (FourCC::OSG1, &osg1),
        (FourCC::PSV0, &psv0),
    ])
}

/// A container's `ISG1` or `OSG1`, as the emitter parses it.
fn part(bytes: &[u8], fourcc: FourCC) -> Vec<u8> {
    let c = Container::parse(bytes).unwrap();
    c.part(fourcc).unwrap().data.to_vec()
}

/// The rows of a container's `ISG1` or `OSG1`, parsed.
fn parsed(bytes: &[u8], fourcc: FourCC) -> Vec<SigElement> {
    super::signature(&part(bytes, fourcc)).unwrap()
}

/// `(mask, read-or-never-written)` of every row, as the part has them: the
/// two bytes at +24 and +25 of each 32-byte row.
fn raw_masks(bytes: &[u8]) -> Vec<(u8, u8)> {
    let part = part(bytes, FourCC::OSG1);
    let count = u32::from_le_bytes(part[0..4].try_into().unwrap()) as usize;
    (0..count)
        .map(|i| (part[8 + 32 * i + 24], part[8 + 32 * i + 25]))
        .collect()
}

#[test]
fn the_bodies_declare_what_the_container_says() {
    let majority = gs_container(&majority_inputs(), &majority_outputs());
    let minority = gs_container(&minority_inputs(), &minority_outputs());

    // The rows the title's containers carry, byte for byte: the mask is the
    // element's own columns, the second byte the ones never written (an
    // output) or the ones read (an input).
    assert_eq!(raw_masks(&majority), [(0x0f, 0x00), (0x01, 0x0e), (0x0f, 0x00), (0x03, 0x0c), (0x07, 0x08)]);
    assert_eq!(raw_masks(&minority), [(0x0f, 0x00), (0x01, 0x0e), (0x0f, 0x00), (0x07, 0x08)]);
    let inputs_of = |bytes: &[u8]| {
        let part = part(bytes, FourCC::ISG1);
        let count = u32::from_le_bytes(part[0..4].try_into().unwrap()) as usize;
        (0..count)
            .map(|i| (part[8 + 32 * i + 24], part[8 + 32 * i + 25]))
            .collect::<Vec<_>>()
    };
    assert_eq!(inputs_of(&majority), [(0x0f, 0x07), (0x03, 0x03)]);
    assert_eq!(inputs_of(&minority), [(0x0f, 0x07)]);

    // A geometry shader's inputs carry the vertex shader's outputs: the
    // position first, then the attribute the forwarding body copies.
    assert_eq!(
        parsed(&majority, FourCC::ISG1)
            .iter()
            .map(|e| (e.name.as_str(), e.index, e.kind, e.comp, e.row, e.col, e.cols))
            .collect::<Vec<_>>(),
        [
            ("SV_Position", 0, 3, 9, Some(0), 0, 4),
            ("TEXCOORD", 0, 0, 9, Some(1), 0, 2),
        ]
    );
    assert_eq!(
        parsed(&majority, FourCC::OSG1)
            .iter()
            .map(|e| (e.name.as_str(), e.index, e.kind, e.comp, e.row, e.col, e.cols))
            .collect::<Vec<_>>(),
        [
            ("SV_Position", 0, 3, 9, Some(0), 0, 4),
            ("TEXCOORD", 0, 0, 5, Some(1), 0, 1),
            ("TEXCOORD", 1, 0, 9, Some(2), 0, 4),
            ("TEXCOORD", 2, 0, 9, Some(3), 0, 2),
            ("TEXCOORD", 3, 0, 9, Some(4), 0, 3),
        ]
    );

    // The minority body declares one input and four outputs, and puts the
    // normal where the majority has the forwarded pair.
    assert_eq!(parsed(&minority, FourCC::ISG1).len(), 1);
    assert_eq!(
        parsed(&minority, FourCC::OSG1)
            .iter()
            .map(|e| (e.name.as_str(), e.index, e.row, e.cols))
            .collect::<Vec<_>>(),
        [
            ("SV_Position", 0, Some(0), 4),
            ("TEXCOORD", 0, Some(1), 1),
            ("TEXCOORD", 1, Some(2), 4),
            ("TEXCOORD", 3, Some(3), 3),
        ]
    );
}

#[test]
fn the_geometry_stage_declares_a_triangle_and_three_vertices() {
    for (inputs, outputs, rows) in [
        (majority_inputs(), majority_outputs(), (2u8, 5u8)),
        (minority_inputs(), minority_outputs(), (1, 4)),
    ] {
        let bytes = gs_container(&inputs, &outputs);
        let psv = part(&bytes, FourCC::PSV0);
        let u32_at = |at: usize| u32::from_le_bytes(psv[at..at + 4].try_into().unwrap());
        // The part is the info's size, then the info itself.
        let info = 4;
        assert_eq!(u32_at(0) as usize, 48, "the runtime info's size");
        // The geometry state: triangles in, triangle strips out, one stream,
        // `SV_Position` written, three vertices.
        assert_eq!(u32_at(info), 3, "input primitive");
        assert_eq!(u32_at(info + 4), 5, "output topology");
        assert_eq!(u32_at(info + 8), 1, "stream mask");
        assert_eq!(psv[info + 12], 1, "position written");
        assert_eq!((psv[info + 26], psv[info + 27]), (3, 0), "max vertices");
        // Stage 2 (geometry), and the rows and vectors a link checks.
        assert_eq!(psv[info + 24], 2, "stage");
        assert_eq!((psv[info + 28], psv[info + 29]), rows, "rows in and out");
        assert_eq!((psv[info + 31], psv[info + 32]), rows, "vectors in and out");
    }
}

/// The dwords `(vertex, dword in its record)` a run of ring writes fills.
fn written(writes: &[(u32, u8, u8)], per_vertex: u8) -> Vec<(u8, u8)> {
    let mut out = Vec::new();
    for &(_, offset0, offset1) in writes {
        for dword in [offset0, offset1] {
            out.push((dword / per_vertex, dword % per_vertex));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The dwords an output signature declares (`mask`) and the ones it says are
/// written (`mask & !never_written`).
fn declared(outputs: &[SigElement]) -> (Vec<u8>, Vec<u8>) {
    let mut all = Vec::new();
    let mut written = Vec::new();
    for e in outputs {
        let row = e.row.expect("an output without a register") as u8;
        let never = !((e.usage) << e.col) & 0xf;
        for col in 0..4u8 {
            if e.col <= col && col < e.col + e.cols {
                let dword = 4 * row + col;
                all.push(dword);
                if never >> col & 1 == 0 {
                    written.push(dword);
                }
            }
        }
    }
    (all, written)
}

#[test]
fn every_ring_dword_is_declared_and_every_declared_component_is_written() {
    for (outputs, writes, per_vertex, values, record, outside) in [
        (
            majority_outputs(),
            &MAJORITY_RING[..],
            MAJORITY_VERTEX,
            &MAJORITY_VALUES[..],
            0xf0u32,
            vec![5u8, 6, 7, 14, 15, 19],
        ),
        (
            minority_outputs(),
            &MINORITY_RING[..],
            MINORITY_VERTEX,
            &MINORITY_VALUES[..],
            0xc0,
            vec![5, 6, 7, 15],
        ),
    ] {
        // The record is the output registers, four dwords each, times three
        // vertices: what the body multiplies the lane by.
        assert_eq!(4 * outputs.len() as u8, per_vertex);
        assert_eq!(3 * 4 * u32::from(per_vertex), record);

        // The offsets are the instruction's own fields, in units of four
        // bytes, and every write lands inside the three vertices.
        for &(word0, offset0, offset1) in writes {
            assert_eq!(word0 & 0xff, u32::from(offset0), "{word0:#010x}");
            assert_eq!((word0 >> 8) & 0xff, u32::from(offset1), "{word0:#010x}");
            assert_eq!(word0 >> 26, 0x36, "not a DS instruction: {word0:#010x}");
            assert!(offset1 < 3 * per_vertex);
        }

        // The writes fill the table in `MAJORITY_VALUES`/`MINORITY_VALUES`,
        // for each of the three vertices.
        let mut expected: Vec<(u8, u8)> = values
            .iter()
            .flat_map(|&(dword, _)| (0..3u8).map(move |vertex| (vertex, dword)))
            .collect();
        expected.sort_unstable();
        assert_eq!(written(writes, per_vertex), expected, "the writes and the table disagree");

        // Every dword written is inside exactly one element of `OSG1`, and
        // that element says it writes it.
        let (all, declared_written) = declared(&outputs);
        for (vertex, dword) in written(writes, per_vertex) {
            let claimed: Vec<&SigElement> = outputs
                .iter()
                .filter(|e| {
                    e.row == Some(u32::from(dword / 4))
                        && e.col <= dword % 4
                        && dword % 4 < e.col + e.cols
                })
                .collect();
            assert_eq!(claimed.len(), 1, "vertex {vertex} dword {dword}: {claimed:?}");
            assert!(
                declared_written.contains(&dword),
                "vertex {vertex} dword {dword}: {} {} says it does not write it",
                claimed[0].name,
                claimed[0].index
            );
        }

        // Coverage the other way: no declared component is left out, so the
        // dwords no write fills are exactly the ones no element claims.
        let filled: Vec<u8> = {
            let mut d: Vec<u8> = written(writes, per_vertex).into_iter().map(|(_, d)| d).collect();
            d.sort_unstable();
            d.dedup();
            d
        };
        assert_eq!(filled, {
            let mut d = declared_written.clone();
            d.sort_unstable();
            d
        }, "declared and written differ");
        let unfilled: Vec<u8> = (0..per_vertex).filter(|d| !filled.contains(d)).collect();
        assert_eq!(unfilled, outside, "the dwords no write and no element claims");
        assert!(all.iter().all(|d| filled.contains(d)), "a declared component nothing writes");
    }
}

#[test]
fn the_forwarded_pair_is_the_producers_fourth_and_fifth_dword() {
    // The majority body loads dwords 4 and 5 of each vertex (`ds_read2_b32
    // v[6:7], <vertex> offset0:4 offset1:5`) and stores them to dwords 12
    // and 13 of that vertex's record, which `OSG1` declares as `TEXCOORD2`:
    // the input's `TEXCOORD0`. So the producer's `TEXCOORD0` has to be its
    // register 1, columns x and y.
    let outputs = majority_outputs();
    let forwarded = outputs.iter().find(|e| e.row == Some(3)).unwrap();
    assert_eq!((forwarded.name.as_str(), forwarded.index), ("TEXCOORD", 2));
    assert_eq!((forwarded.col, forwarded.cols), (0, 2));
    // dwords 0-2 of the item are the position, which both bodies read.
    let position = outputs.iter().find(|e| e.kind == 3).unwrap();
    assert_eq!((position.row, position.cols), (Some(0), 4));
    // The minority body writes the normal where the majority writes the
    // forwarded pair, so its `TEXCOORD3` is at register 3.
    let minority = minority_outputs();
    assert!(minority.iter().any(|e| (e.name.as_str(), e.index, e.row) == ("TEXCOORD", 3, Some(3))));
    assert!(!minority.iter().any(|e| e.index == 2));
}

/// A producer: the components of its output it writes, and the dwords of one
/// vertex's item its code fills.
struct Producer {
    outputs: Vec<SigElement>,
    /// The LDS item per vertex, in dwords.
    item: u32,
}

/// Why a producer cannot feed a body, or `Ok` when it can: every dword the
/// body reads must be a component the producer's signature says it writes,
/// at the producer's own register, inside its item.
fn coherent(reads: &[u8], producer: &Producer) -> Result<(), String> {
    for &dword in reads {
        let (row, col) = (u32::from(dword / 4), dword % 4);
        let element = producer
            .outputs
            .iter()
            .find(|e| e.row == Some(row) && e.col <= col && col < e.col + e.cols)
            .ok_or_else(|| format!("no output element at register {row}, column {col}"))?;
        if ((element.usage) << element.col) >> col & 1 == 0 {
            return Err(format!(
                "{} {} does not write its column {col}",
                element.name, element.index
            ));
        }
        if u32::from(dword) >= producer.item {
            return Err(format!(
                "dword {dword} is past the producer's {}-dword item",
                producer.item
            ));
        }
    }
    Ok(())
}

/// The producer whose body writes six dwords per lane (`lit(32)` per lane,
/// `ds_write2_b64` for dwords 0-3, `ds_write_b64` at byte 16): the position
/// and the attribute the majority body forwards.
fn producer_of_six() -> Producer {
    Producer {
        outputs: vec![position(0b1111), element("TEXCOORD", 0, 0, 9, 1, 0, 2, 0b11)],
        item: 8,
    }
}

/// The producer that writes four dwords per lane (`lit(16)` per lane, one
/// `ds_write2_b64`): the position alone, and its `OSG1` says so.
fn producer_of_four() -> Producer {
    Producer {
        outputs: vec![position(0b1111)],
        item: 4,
    }
}

#[test]
fn a_producer_feeds_a_body_only_when_its_item_holds_what_the_body_reads() {
    // Both bodies take the position from dwords 0-2 of the item.
    assert_eq!(coherent(&MAJORITY_READS, &producer_of_six()), Ok(()));
    assert_eq!(coherent(&MINORITY_READS, &producer_of_four()), Ok(()));
    // A six-dword producer also serves the minority body: its reads are a
    // subset, and the producer declares nothing the body refuses.
    assert_eq!(coherent(&MINORITY_READS, &producer_of_six()), Ok(()));

    // Four dwords cannot carry the forwarded attribute: the body reads
    // dwords 4 and 5, which the four-dword producer neither writes nor
    // leaves room for.
    let why = coherent(&MAJORITY_READS, &producer_of_four()).unwrap_err();
    assert!(why.contains("register 1"), "{why}");

    // A producer that declares the attribute but leaves the item too short
    // is refused as well: the dwords must be inside the item.
    let mut short = producer_of_six();
    short.item = 5;
    let why = coherent(&MAJORITY_READS, &short).unwrap_err();
    assert!(why.contains("5-dword item"), "{why}");

    // And one that declares the attribute without writing it is refused,
    // which is what the signature's never-written byte says.
    let mut unwritten = producer_of_six();
    unwritten.outputs[1].usage = 0;
    let why = coherent(&MAJORITY_READS, &unwritten).unwrap_err();
    assert!(why.contains("does not write"), "{why}");

    // The semantic link: a body's inputs are named, and the producers'
    // outputs carry the same names at the same registers.
    for (inputs, producer) in [
        (majority_inputs(), producer_of_six()),
        (minority_inputs(), producer_of_four()),
    ] {
        for input in &inputs {
            let found = producer
                .outputs
                .iter()
                .find(|o| o.name == input.name && o.index == input.index)
                .unwrap_or_else(|| panic!("{} {} not produced", input.name, input.index));
            assert_eq!(found.row, input.row, "{} {} at another register", input.name, input.index);
        }
    }
    // The four-dword producer forwards no attribute, which is what the
    // minority body's signature asks for: it declares the position alone.
    assert_eq!(minority_inputs().len(), 1);
    assert_eq!(producer_of_four().outputs.len(), 1);
}

#[test]
fn the_two_bodies_differ_only_in_the_forwarded_attribute() {
    // Same position, same axis code, same constants, same normal: the
    // minority drops the input's `TEXCOORD0`, the `OSG1` row it would go to,
    // and the two dwords it filled, so its normal sits a dword lower.
    let majority: Vec<u8> = MAJORITY_VALUES.iter().map(|&(d, _)| d).collect();
    let minority: Vec<u8> = MINORITY_VALUES.iter().map(|&(d, _)| d).collect();
    assert_eq!(minority.len() + 2, majority.len(), "two dwords less a vertex");
    assert_eq!(MAJORITY_RING.len() - MINORITY_RING.len(), 3, "one write less a vertex");
    let only_minority: Vec<u8> = minority.iter().copied().filter(|d| !majority.contains(d)).collect();
    assert_eq!(only_minority, [14], "the normal's last dword, moved down two");
    let only_majority: Vec<u8> = majority.iter().copied().filter(|d| !minority.contains(d)).collect();
    assert_eq!(only_majority, [16, 17, 18], "the normal's dwords in the forwarding body");
    // The first three rows of the two output signatures agree: the position,
    // the axis code and the constants.
    for (a, b) in majority_outputs().iter().zip(minority_outputs().iter()).take(3) {
        assert_eq!(
            (a.name.as_str(), a.index, a.kind, a.comp, a.cols),
            (b.name.as_str(), b.index, b.kind, b.comp, b.cols)
        );
    }
    // Two instructions more a vertex: the loads off the input and the store
    // into the forwarded pair (6 loads and 3 writes more, 9 fewer elsewhere).
    assert_eq!(MAJORITY_RING.len(), 21);
    assert_eq!(MINORITY_RING.len(), 18);
}

/// The prologue of the majority body, hand-assembled from the words the
/// title's containers carry, plus one item read pair, one single read, the
/// ring base and one record write.
const BODY: [u32; 15] = [
    0x3406_0082, // v_lshlrev_b32 v3, 2, v0
    0x3402_0282, // v_lshlrev_b32 v1, 2, v1
    0x3410_00F9, // v_lshlrev_b32 v8, s1, v0  (src1_sel: WORD_1)
    0x0586_0601,
    0x3614_06FF, // v_and_b32 v10, lit(0x3fffc), v3
    0x0003_FFFC,
    0x360C_02FF, // v_and_b32 v6, lit(0x3fffc), v1
    0x0003_FFFC,
    0xD8DC_0100, // ds_read2_b32 v[0:1], v6 offset1:1
    0x0000_0006,
    0xD8D8_0008, // ds_read_b32 v13, v6 offset:8
    0x0D00_0006,
    0xD8DC_0100, // ds_read2_b32 v[2:3], v8 offset1:1 (v0's high half)
    0x0200_0008,
    0xBF81_0000, // s_endpgm
];

/// [`BODY`] plus the ring base and one two-dword record write.
fn body_with_ring() -> Vec<u32> {
    let mut words: Vec<u32> = BODY
        .iter()
        .take(BODY.len() - 1)
        .copied()
        .collect::<Vec<_>>();
    words.extend([
        0xD543_000C, // v_mad_u32_u24 v12, lit(0xf0), v2, s0
        0x0002_04FF,
        0x0000_00F0,
        0xD838_0B0A, // ds_write2_b32 v12, v10, v11 offset0:10 offset1:11
        0x000B_0A0C,
        0xBF81_0000, // s_endpgm
    ]);
    words
}

fn geometry_program(words: &[u32]) -> (super::super::ir::Program, crate::native::NativeProgram) {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = crate::native::NativeProgram {
        stage: crate::native::HwStage::Gs,
        wave64: false,
        vgprs: 32,
        layout: Vec::new(),
        used: Vec::new(),
        io: crate::native::StageIo::Gs(crate::native::GsIo {
            vertices: 3,
            cut: true,
        }),
        code: code.clone(),
    };
    let p = super::super::ir::build(&code, false, 32).unwrap();
    (p, native)
}

#[test]
fn a_geometry_body_declares_its_items_and_its_record() {
    let (p, native) = geometry_program(&body_with_ring());
    let io = super::super::io::raise(&p, &native).unwrap();
    // Three vertices and one cut, off the sends the stage record counts.
    assert_eq!((io.vertices, io.cut), (3, true));
    // The reads: `v6` is `v1`'s low half (vertex 2), dwords 0, 1 and 2 of its
    // item — `SV_Position`'s x, y, z of that vertex.
    let mut reads: Vec<(u8, u8, u8)> = io
        .inputs
        .iter()
        .filter_map(|(_, i)| match *i {
            super::super::io::Input::GsAttribute { row, channel, vertex } => {
                Some((row, channel, vertex))
            }
            _ => None,
        })
        .collect();
    reads.sort_unstable();
    assert_eq!(reads, [(0, 0, 1), (0, 0, 2), (0, 1, 1), (0, 1, 2), (0, 2, 2)]);
    // The write: dwords 10 and 11 of the first record (vertex 0, register 2,
    // columns 2 and 3) are two exports of that vertex.
    let mut writes: Vec<(u8, u8, u8)> = io
        .exports
        .iter()
        .map(|e| match e.target {
            super::super::io::Target::Param { row, .. } => {
                let col = (0..4u8).find(|&c| e.values[usize::from(c)].is_some()).unwrap();
                (e.vertex, row, col)
            }
            other => panic!("{other:?}"),
        })
        .collect();
    writes.sort_unstable();
    assert_eq!(writes, [(0, 2, 2), (0, 2, 3)]);

    // A body without the record gets no exports, and the vertex offsets the
    // prologue scales are hardware state either way.
    let (p, native) = geometry_program(&BODY);
    let io = super::super::io::raise(&p, &native).unwrap();
    assert!(io.exports.is_empty());
    assert!(io.inputs.iter().any(|(_, i)| *i
        == super::super::io::Input::GsVertexOffsets));
    // (s1 is the one system SGPR this body reads; the other seven are
    // declared loaded all the same.)
    assert!(io.inputs.iter().any(|(_, i)| *i
        == super::super::io::Input::GsSystem(1)));
}

#[test]
fn a_pair_of_lds_offsets_is_in_dwords_not_bytes() {
    // `ds_write2_b32 …, offset0:10 offset1:11` fills the dwords at bytes 40
    // and 44; the byte form (`offset0 | offset1 << 8`) would put them at 10
    // and 11 instead, on top of `SV_Position.z`.
    assert_eq!(
        super::lower::ds_pair_offsets("ds_write2_b32", 10, 11),
        [(40, 1), (44, 1)]
    );
    assert_ne!(
        super::lower::ds_pair_offsets("ds_write2_b32", 10, 11),
        [(10, 1), (11, 1)]
    );
    // The item's two 64-bit writes: byte 0 and byte 8, two dwords each.
    assert_eq!(
        super::lower::ds_pair_offsets("ds_write2_b64", 0, 1),
        [(0, 2), (8, 2)]
    );
    // Strided forms scale by 64 more.
    assert_eq!(
        super::lower::ds_pair_offsets("ds_read2st64_b32", 1, 2),
        [(256, 1), (512, 1)]
    );
}

#[test]
fn the_skeleton_declares_the_stages_rows_and_three_vertices() {
    let container = gs_container(&majority_inputs(), &majority_outputs());
    let shader = super::gs_skeleton(&container).unwrap();
    assert_eq!(shader.stage, crate::native::HwStage::Gs);
    assert!(shader.user_data.is_empty());
    let c = Container::parse(&shader.dxil).unwrap();
    // The rows are the console stage's own, never-written bytes included.
    assert_eq!(
        super::signature(c.part(FourCC::ISG1).unwrap().data)
            .unwrap()
            .iter()
            .map(|e| (e.name.as_str(), e.index, e.row, e.cols))
            .collect::<Vec<_>>(),
        [("SV_Position", 0, Some(0), 4), ("TEXCOORD", 0, Some(1), 2)]
    );
    // The rows the host links against carry the console stage's own masks.
    assert_eq!(
        raw_masks(&shader.dxil),
        [(0x0f, 0x00), (0x01, 0x0e), (0x0f, 0x00), (0x03, 0x0c), (0x07, 0x08)]
    );
    // A geometry program: kind 2 in the DXIL part's header, stage 2 and three
    // vertices in `PSV0`.
    let dxil = c.part(FourCC::DXIL).unwrap().data;
    assert_eq!(u32::from_le_bytes(dxil[0..4].try_into().unwrap()) >> 16, 2, "program kind");
    let psv = c.part(FourCC::PSV0).unwrap().data;
    let u32_at = |at: usize| u32::from_le_bytes(psv[at..at + 4].try_into().unwrap());
    assert_eq!(psv[4 + 24], 2, "stage");
    assert_eq!(u32_at(4), 3, "input primitive");
    assert_eq!(u32_at(8), 5, "output topology");
    assert_eq!((psv[4 + 26], psv[4 + 27]), (3, 0), "max vertices");
    assert_eq!((psv[4 + 28], psv[4 + 29]), (2, 5), "rows");
}
// ---- stage 2: the fold ----------------------------------------------------

/// `ds_write2_b32 vdst, data0, data1 offset0 offset1`.
fn write2(offset0: u8, offset1: u8, data0: u8, data1: u8) -> [u32; 2] {
    [
        0xD838_0000 | u32::from(offset1) << 8 | u32::from(offset0),
        u32::from(data1) << 16 | u32::from(data0) << 8 | 12,
    ]
}

/// `ds_read2_b32 v[dst:dst+1], addr offset0 offset1`.
fn read2(offset0: u8, offset1: u8, dst: u8, addr: u8) -> [u32; 2] {
    [
        0xD8DC_0000 | u32::from(offset1) << 8 | u32::from(offset0),
        u32::from(dst) << 24 | u32::from(addr),
    ]
}

/// `ds_read_b32 vdst, addr offset`.
fn read1(offset: u8, dst: u8, addr: u8) -> [u32; 2] {
    [
        0xD8D8_0000 | u32::from(offset),
        u32::from(dst) << 24 | u32::from(addr),
    ]
}

/// The prologue the title's bodies carry, the record base's literal set to
/// `record` (0xf0 for five output rows, 0xc0 for four).
fn prologue(record: u32) -> Vec<u32> {
    vec![
        0x3406_0082, // v3 = v0 << 2
        0x3402_0282, // v1 = v1 << 2
        0x3410_00F9, 0x0586_0601, // v8 = (v0 >> 16) << 2
        0x3614_06FF, 0x0003_FFFC, // v10 = (v0 << 2) & 0x3fffc
        0x360C_02FF, 0x0003_FFFC, // v6 = (v1 << 2) & 0x3fffc
        0xD543_000C, 0x0002_04FF, record, // v12 = record * lane + ring
    ]
}

/// A body of the title's shape: three item reads, then `ring`'s writes, then
/// one emit per vertex and one cut.
fn body(record: u32, ring: &[(u32, u8, u8)], vertices: u32) -> Vec<u32> {
    let mut w = prologue(record);
    w.extend(read2(0, 1, 0, 0x0A)); // v[0:1]: item dwords 0, 1
    w.extend(read2(2, 3, 2, 0x0A)); // v[2:3]: dwords 2, 3
    w.extend(read1(16, 4, 0x0A)); // v4: dword 4
    // One vertex's record at a time, its emit after it: the order the console
    // bodies keep (and what the export path checks).
    let per = ring.len() / vertices.max(1) as usize;
    for k in 0..vertices as usize {
        for &(_, o0, o1) in ring.iter().skip(k * per).take(per) {
            w.extend(write2(o0, o1, o0 % 5, o1 % 5));
        }
        w.push(0xBF90_0022); // s_sendmsg(MSG_GS, GS_OP_EMIT)
    }
    w.push(0xBF90_0012); // s_sendmsg(MSG_GS, GS_OP_CUT)
    w.push(0xBF81_0000); // s_endpgm
    w
}

fn geometry_native(words: &[u32], vertices: u32) -> crate::native::NativeProgram {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    crate::native::NativeProgram {
        stage: crate::native::HwStage::Gs,
        wave64: false,
        vgprs: 64,
        layout: Vec::new(),
        used: Vec::new(),
        io: crate::native::StageIo::Gs(crate::native::GsIo {
            vertices,
            cut: vertices > 0,
        }),
        code,
    }
}

/// The IR and its raised I/O, with the ring's preamble dropped as the
/// translator does it.
fn raised_body(
    words: &[u32],
    vertices: u32,
) -> (
    super::super::ir::Program,
    crate::native::NativeProgram,
    crate::io::Io,
) {
    let native = geometry_native(words, vertices);
    let mut p = crate::spill::build(&native).unwrap();
    super::drop_ring_preamble(&mut p);
    let io = crate::io::raise(&p, &native).unwrap();
    (p, native, io)
}

/// The whole pipeline for a body: IR, resources, I/O, DXIL.
fn emit_body(
    words: &[u32],
    inputs: &[SigElement],
    outputs: &[SigElement],
    vertices: u32,
) -> Result<super::HostShader, crate::ShaderError> {
    let native = geometry_native(words, vertices);
    let mut p = crate::spill::build(&native)?;
    super::drop_ring_preamble(&mut p);
    let container = gs_container(inputs, outputs);
    let c = Container::parse(&container)?;
    let st = crate::structure::structure(&p)?;
    let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = crate::io::raise(&p, &native)?;
    super::emit(&c, &native, &p, &st, &io, &res)
}

/// The `(vertex, register, column)` a body's exports fill.
fn exported(io: &crate::io::Io) -> Vec<(u8, u8, u8)> {
    let mut out: Vec<(u8, u8, u8)> = io
        .exports
        .iter()
        .filter_map(|e| match e.target {
            crate::io::Target::Param { row, .. } => {
                let col = (0..4u8).find(|&c| e.values[usize::from(c)].is_some())?;
                Some((e.vertex, row, col))
            }
            _ => None,
        })
        .collect();
    out.sort_unstable();
    out
}

#[test]
fn the_fold_recognises_both_record_sizes() {
    for record in [MAJORITY_RECORD, MINORITY_RECORD] {
        let words = body(record, &[], 3);
        let (p, _native, io) = raised_body(&words, 3);
        let ring = io.ring.as_ref().expect("a ring");
        assert_eq!(ring.vertex_dwords, record / 12, "record {record:#x}");
        assert!(ring.base.is_some() && ring.items.iter().all(Option::is_some));
        // The preamble's load and the EXEC prologue went with it, so nothing
        // reads an unclaimed user-data address any more and nothing masks.
        assert!(
            !p.blocks
                .iter()
                .flat_map(|b| &b.insts)
                .any(|i| i.name() == "s_load_dword" || i.name() == "s_bfm_b64"),
            "the ring preamble survives"
        );
    }
}

#[test]
fn a_record_write_fills_the_documented_dwords() {
    for (record, writes, values) in [
        (MAJORITY_RECORD, &MAJORITY_RING[..], &MAJORITY_VALUES[..]),
        (MINORITY_RECORD, &MINORITY_RING[..], &MINORITY_VALUES[..]),
    ] {
        let ring: Vec<(u32, u8, u8)> = writes.to_vec();
        let words = body(record, &ring, 3);
        let (_p, _native, io) = raised_body(&words, 3);
        // Every dword of the table, for each of the three vertices, through
        // the offsets the body carries: 42 of them for five rows, 36 for four.
        let mut expected: Vec<(u8, u8, u8)> = (0..3u8)
            .flat_map(|vertex| {
                values
                    .iter()
                    .map(move |&(dword, _)| (vertex, dword / 4, dword % 4))
            })
            .collect();
        expected.sort_unstable();
        assert_eq!(exported(&io), expected, "record {record:#x}");
        assert_eq!(io.exports.len(), 3 * values.len());
    }
}

#[cfg(windows)]
fn dump_dxil(dxil: &[u8]) -> Option<String> {
    let dxc = match std::env::var_os("VICTORY_PC_DXC") {
        Some(p) => std::path::PathBuf::from(p),
        None => super::validator::Validator::default_path()?.with_file_name("dxc.exe"),
    };
    if !dxc.exists() {
        return None;
    }
    let file = std::env::temp_dir().join(format!("victory-gs-{}.dxil", std::process::id()));
    std::fs::write(&file, dxil).ok()?;
    let out = std::process::Command::new(dxc)
        .arg("-dumpbin")
        .arg(&file)
        .output()
        .ok()?;
    let _ = std::fs::remove_file(&file);
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn the_emitted_body_stores_three_vertices_and_emits_each() {
    let ring: Vec<(u32, u8, u8)> = MAJORITY_RING.to_vec();
    let words = body(MAJORITY_RECORD, &ring, 3);
    let shader = emit_body(&words, &majority_inputs(), &majority_outputs(), 3).unwrap();
    assert_eq!(shader.stage, crate::native::HwStage::Gs);
    // The container is a geometry stage of three vertices.
    let c = Container::parse(&shader.dxil).unwrap();
    let psv = c.part(FourCC::PSV0).unwrap().data;
    assert_eq!(psv[4 + 24], 2, "stage");
    assert_eq!((psv[4 + 26], psv[4 + 27]), (3, 0), "max vertices");
    assert_eq!(u32::from_le_bytes(psv[4..8].try_into().unwrap()), 3, "triangle in");
    assert_eq!(u32::from_le_bytes(psv[8..12].try_into().unwrap()), 5, "strip out");
    #[cfg(windows)]
    if let Some(text) = dump_dxil(&shader.dxil) {
        // (the declarations are counted apart: one per op, two for the
        // store the two component types need)
        assert_eq!(text.matches("call void @dx.op.storeOutput").count(), 42);
        assert_eq!(text.matches("call void @dx.op.emitStream").count(), 3);
        assert_eq!(text.matches("call void @dx.op.cutStream").count(), 1);
        // The item reads keep the vertex they came from: v10 is vertex 0.
        assert!(
            text.contains("dx.op.loadInput.f32(i32 4, i32 0, i32 0, i8 0, i32 0)"),
            "no loadInput of vertex 0"
        );
        assert!(text.contains("i8 1, i32 0"), "no second column");
    }
}

#[test]
fn a_non_geometry_program_keeps_its_lds() {
    // A compute program's `ds_write2_b32` is still an LDS store: no ring, no
    // per-vertex exports, no vertices.
    let words: Vec<u32> = vec![
        0xD838_0100, 0x0000_0000, // ds_write2_b32 v0, v0, v1 offset1:1
        0xBF81_0000, // s_endpgm
    ];
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = crate::native::NativeProgram {
        stage: crate::native::HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: Vec::new(),
        used: Vec::new(),
        io: crate::native::StageIo::Cs(crate::native::ComputeIo {
            rsrc2: 0,
            threads: [1, 1, 1],
        }),
        code,
    };
    let p = crate::spill::build(&native).unwrap();
    let io = crate::io::raise(&p, &native).unwrap();
    assert!(io.ring.is_none(), "a compute program has no ring");
    assert!(io.exports.is_empty(), "and no per-vertex exports");
    assert_eq!(io.vertices, 0);
}
