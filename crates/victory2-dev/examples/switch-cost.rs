//! What a pipeline switch costs the card, with no game and no layer in the way
//! (`cargo run --release -p victory2-dev --example switch-cost`).
//!
//! The plan's question (t22): the game's runs cost 37.7 µs each and a switch is
//! said to be 14–20 µs of that. Is that the card's own price, or is it what our
//! command stream does on the way to a draw? A game run cannot answer it: the
//! title's own footprint grows to 21 GB of memory and 12 GB of video memory, so
//! a switch measured there is a switch measured while the machine pages.
//!
//! Here every PSO is a trivial one (one VS, one PS, no render target, no depth,
//! nothing bound), so the only thing that varies between the arms is the
//! `SetPipelineState` itself:
//!
//! * `switch`: 1,038 different PSOs, each bound once, then one draw each;
//! * `same`:   one PSO bound once, then 1,038 draws;
//! * `rebind`: one PSO bound 1,038 times, then one draw each.
//!
//! `switch − same` over 1,038 is the price of a switch; `rebind − same` says
//! what a `SetPipelineState` that changes nothing costs. Wall clock per frame is
//! taken after a fence wait, so the submission's own cost is in every arm alike.

use std::time::Instant;

use victory2_dev::{compile, device, empty_root_signature};
use windows::Win32::Foundation::{CloseHandle, WAIT_EVENT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
use windows::core::Interface;

const SWITCHES: usize = 1_038;
const FRAMES: usize = 300;

const VS: &str = r#"
struct VSOut { float4 pos : SV_Position; };
VSOut main(uint id : SV_VertexID) {
    float2 p[3] = { float2(-1, -1), float2(3, -1), float2(-1, 3) };
    VSOut o;
    o.pos = float4(p[id], 0.0, 1.0);
    return o;
}
"#;

const PS: &str = r#"
float4 main() : SV_Target { return float4(0.0, 1.0, 0.0, 1.0); }
"#;

/// Heavier pixel shaders (t27): more arithmetic and more registers each, so a
/// bind that changes one is a bind that changes shader, not just rasterizer state.
fn heavier(adds: usize) -> String {
    let mut body = String::from("float4 main() : SV_Target {
    float4 c = float4(0.0, 1.0, 0.0, 1.0);
");
    for i in 0..adds {
        body.push_str(&format!("    c = mad(c, {:.6}, float4(0.001, 0.002, 0.003, 0.004));
", 1.0 + (i % 7) as f64 * 0.01));
    }
    body.push_str("    return c;
}
");
    body
}

/// One graphics pipeline state per `bias`: same shaders, different rasterizer,
/// so every one of them is a different object the driver cannot fold.
fn pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    vs: &windows::Win32::Graphics::Direct3D::ID3DBlob,
    ps: &windows::Win32::Graphics::Direct3D::ID3DBlob,
    bias: i32,
) -> windows::core::Result<ID3D12PipelineState> {
    // SAFETY: live blobs; the bytes outlive the call, which copies what it needs.
    let (vs_code, vs_size) = unsafe { (vs.GetBufferPointer(), vs.GetBufferSize()) };
    // SAFETY: as above.
    let (ps_code, ps_size) = unsafe { (ps.GetBufferPointer(), ps.GetBufferSize()) };
    let held = Some(root.clone());
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        // SAFETY: the option holds a live interface, which is what the field means.
        pRootSignature: unsafe { std::mem::transmute_copy(&held) },
        VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs_code, BytecodeLength: vs_size },
        PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps_code, BytecodeLength: ps_size },
        BlendState: D3D12_BLEND_DESC {
            AlphaToCoverageEnable: false.into(),
            IndependentBlendEnable: false.into(),
            RenderTarget: [D3D12_RENDER_TARGET_BLEND_DESC::default(); 8],
        },
        SampleMask: u32::MAX,
        RasterizerState: D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_NONE,
            FrontCounterClockwise: false.into(),
            DepthBias: bias,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: true.into(),
            MultisampleEnable: false.into(),
            AntialiasedLineEnable: false.into(),
            ForcedSampleCount: 0,
            ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
        },
        DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: false.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
            DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            StencilEnable: false.into(),
            ..Default::default()
        },
        InputLayout: D3D12_INPUT_LAYOUT_DESC::default(),
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        RTVFormats: [
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
        ],
        DSVFormat: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        NodeMask: 0,
        CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
        Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
        ..Default::default()
    };
    // SAFETY: a live description naming a live signature and live blobs.
    unsafe { device.CreateGraphicsPipelineState(&desc) }
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

fn main() -> windows::core::Result<()> {
    let device = device()?;
    // SAFETY: plain object creation on a live device.
    let (queue, allocator, list, fence, event) = unsafe {
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        // (It comes out open; a list is reset only once it is closed.)
        list.Close()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        (queue, allocator, list, fence, event)
    };
    let root = empty_root_signature(&device)?;
    // A real render target, so the draws are work the card has to do and not a
    // state object being swapped in front of nothing (t25).
    let (rtv, _rtv_heap, _rtv_target) = unsafe {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut target: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            None,
            &mut target,
        )?;
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        })?;
        let rtv = heap.GetCPUDescriptorHandleForHeapStart();
        device.CreateRenderTargetView(target.as_ref().unwrap(), None, rtv);
        // The resource has to outlive its descriptor and every frame that names
        // it: dropped here, the RTV points at freed memory — that was the
        // segfault of t25 (exit 139, no message), found by keeping it in scope.
        (rtv, heap, target.expect("a render target"))
    };
    // The card's own clock around each frame: the wall clock is the recording
    // thread's, and a frame of 1,038 near-empty draws is bound by that, not by
    // the card (t22, first run: 0.16 ms a frame, 0.11 µs a switch).
    let (heap, readback) = unsafe {
        let mut heap: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(
            &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 },
            &mut heap,
        )?;
        (heap.unwrap(), {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 16,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..Default::default()
            };
            let mut back: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )?;
            back.unwrap()
        })
    };
    let ticks_per_ms = unsafe { queue.GetTimestampFrequency()? } as f64 / 1000.0;
    let vs = compile(VS, "main", "vs_5_1")?;
    let ps = compile(PS, "main", "ps_5_1")?;
    let started = Instant::now();
    let mut states = Vec::with_capacity(SWITCHES);
    for i in 0..SWITCHES {
        states.push(pipeline(&device, &root, &vs, &ps, i as i32)?);
    }
    // The same 1,038 binds, but four different pixel shaders cycling under them
    // (t27): here a bind really does change the program the card runs.
    let heavy: Vec<_> = [4usize, 32, 128, 512]
        .iter()
        .map(|adds| compile(&heavier(*adds), "main", "ps_5_1"))
        .collect::<windows::core::Result<Vec<_>>>()?;
    let mut by_shader = Vec::with_capacity(SWITCHES);
    for i in 0..SWITCHES {
        by_shader.push(pipeline(&device, &root, &vs, &heavy[i % heavy.len()], i as i32)?);
    }
    println!("made {SWITCHES} pipeline states in {:.1} ms", started.elapsed().as_secs_f64() * 1e3);

    // One frame of `draws` draws, with `bind` saying which state each one is
    // given first: `None` leaves the state alone (one bind for the whole frame).
    let mut value = 0u64;
    let mut frame = |bind: Option<&[&ID3D12PipelineState]>, draws: usize, vary: bool| -> windows::core::Result<f64> {
        // SAFETY: one list, reset after its frame has been waited for.
        unsafe {
            list.Reset(&allocator, None)?;
            list.SetGraphicsRootSignature(&root);
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            if let Some(states) = bind {
                for (i, state) in states.iter().take(draws).enumerate() {
                    list.SetPipelineState(*state);
                    list.DrawInstanced(3, if vary { 1 + (i % 8) as u32 } else { 1 }, 0, 0);
                }
            } else {
                for i in 0..draws {
                    list.DrawInstanced(3, if vary { 1 + (i % 8) as u32 } else { 1 }, 0, 0);
                }
            }
            list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &readback, 0);
            list.Close()?;
            let started = Instant::now();
            let generic: ID3D12CommandList = list.cast()?;
            queue.ExecuteCommandLists(&[Some(generic)]);
            value += 1;
            queue.Signal(&fence, value)?;
            fence.SetEventOnCompletion(value, event)?;
            if WaitForSingleObject(event, INFINITE) != WAIT_EVENT(0) {
                return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
            }
            let _wall = started.elapsed().as_secs_f64();
            let mut data = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut data))?;
            let (a, b) = ((data as *const u64).read_volatile(), (data as *const u64).add(1).read_volatile());
            readback.Unmap(0, None);
            allocator.Reset()?;
            if b <= a {
                return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
            }
            Ok((b - a) as f64 / ticks_per_ms / 1e3)
        }
    };

    let first: &ID3D12PipelineState = &states[0];
    let every: Vec<&ID3D12PipelineState> = states.iter().collect();
    // (A frame each first: a fresh queue and a fresh list pay their own set-up.)
    let _ = frame(None, 1, false)?;
    let _ = frame(Some(&every), 8, false)?;
    let _ = frame(None, SWITCHES, false)?;

    let ones: Vec<&ID3D12PipelineState> = vec![first; SWITCHES];
    let root_b = empty_root_signature(&device)?;
    let mut switching = Vec::with_capacity(FRAMES);
    let mut same = Vec::with_capacity(FRAMES);
    let mut rebind = Vec::with_capacity(FRAMES);
    let mut vary = Vec::with_capacity(FRAMES);
    let mut shaders = Vec::with_capacity(FRAMES);
    let every_shader: Vec<&ID3D12PipelineState> = by_shader.iter().collect();
    for _ in 0..FRAMES {
        switching.push(frame(Some(&every), SWITCHES, false)?);
        same.push(frame(None, SWITCHES, false)?);
        rebind.push(frame(Some(&ones), SWITCHES, false)?);
        vary.push(frame(Some(&ones), SWITCHES, true)?);
        shaders.push(frame(Some(&every_shader), SWITCHES, false)?);
    }
    let ms = |v: &[f64]| median(v.to_vec()) * 1e3;
    let (sw, sa, re, va, sh) = (ms(&switching), ms(&same), ms(&rebind), ms(&vary), ms(&shaders));
    let per = |a: f64| (a - sa) * 1e3 / SWITCHES as f64;
    println!("frame of {SWITCHES} draws, median of {FRAMES}:");
    println!("  switch:  {sw:.3} ms  ({:.3} µs a draw with a different PSO each)", sw * 1e3 / SWITCHES as f64);
    println!("  same:    {sa:.3} ms  ({:.3} µs a draw, one bind for the frame)", sa * 1e3 / SWITCHES as f64);
    println!("  rebind:  {re:.3} ms  ({:.3} µs a draw, the same PSO bound every time)", re * 1e3 / SWITCHES as f64);
    println!(
        "  a different PSO: {:.2} µs a switch, {:.2} ms for {SWITCHES} of them",
        per(sw),
        per(sw) * SWITCHES as f64 / 1e3
    );
    println!(
        "  the same PSO again: {:.2} µs a bind, {:.2} ms for {SWITCHES} of them",
        per(re),
        per(re) * SWITCHES as f64 / 1e3
    );
    println!(
        "  shaders: {sh:.3} ms  ({:.3} µs a draw with one of 4 different pixel shaders each: {:.2} µs a switch over the control)",
        sh * 1e3 / SWITCHES as f64,
        (sh - sa) * 1e3 / SWITCHES as f64
    );
    println!(
        "  vary:    {va:.3} ms  ({:.3} µs a draw, same PSO bound every time, the draw changing: {:.2} µs a draw over the control)",
        va * 1e3 / SWITCHES as f64,
        (va - sa) * 1e3 / SWITCHES as f64
    );
    // SAFETY: our own event handle.
    let _ = unsafe { CloseHandle(event) };
    Ok(())
}
