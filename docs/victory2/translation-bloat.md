# 翻译膨胀：源 GFX10 指令 vs 我们发出的 DXIL 指令（离线实测）

一句话：**25,694 个程序、4,056 万条源 ISA 指令对 1.015 亿条 DXIL 指令 = 2.50 倍，不是 5 倍。**
放大几乎全在 ALU（占放大量的 86%），不在描述符/采样路径。而且按每 draw 19.8 µs 的账折算，
2.5 倍的 shader 体量只能解释其中约 6.8 µs —— 翻译膨胀是真实成本，但**不是 60 fps 的第一杠杆**。

本文回答一个问题：「我们发出的 DXIL 是不是比源程序多做了几倍的活」。答案分三段：**实测数字**（§3、
§4）、**推断**（§6）、**仍需验证**（§7）。§1 是方法，§2 是这组数可信的校核。

---

## 1. 方法

### 1.1 工具（新，离线，默认不参与生产）

| 文件 | 作用 |
|---|---|
| `crates/victory-shader/src/bloat.rs` | 一个程序的**两侧**：源侧 `Isa`（按 `gfx10::Fields` 分类）与发出侧 `Dxil`（按 `emit::census` 的 kind），以及比值、分布、类别、排序表的纯函数（带单元测试） |
| `crates/victory-shader/examples/bloat.rs` | 命令行：找容器 → 跑翻译链 → 出报告与 TSV |

开关：`emit::census::force()`（`crates/victory-shader/src/emit/bitcode/census.rs`，**默认关**）。
它只让本线程把 census 计数留下来供 `take()` 读，并且不打 `VICTORY_SHADER_CENSUS` 的逐模块 stderr 行；
不设它时行为与原来逐字节相同（`enabled()` 仍是环境变量的判断）。生产路径没有任何变化。

复现命令（离线，不跑游戏，不需要卡）：

```powershell
$env:TEMP='E:\destop\test\gt6\vt-tmp'; $env:TMP=$env:TEMP; $env:CARGO_TARGET_DIR='E:\vt-cfd'
cargo run --release -p victory-shader --example bloat -- `
  'F:\迅雷下载\GTA6.Xbox.v1.0.2.1-CYBERLEEK\shaders.rpf' --top 30 --tsv E:\destop\test\gt6\vt-tmp\bloat-shaders.tsv
```

本次实测：411.7 MB 的 `shaders.rpf`，28 线程，**102 秒**。

### 1.2 语料

`shaders.rpf`（发行包里唯一装着 shader 的那个 RPF）里按 SGD5 记录标记找到 **26,503 个记录**：
25,889 个容器带控制台程序、614 个是重复（同一容器在归档里出现两次，按内容去重）、
**25,694 个程序被量到**、390 个程序翻译被拒（195 个「这个阶段的 I/O 还不支持」、195 个
「SGPR 里不是根参数基址的地址」——都在 `emit` 之前，与本文无关）。

> 注意：`sources()` 那条路要求文件里出现字面量 `SGD5` 才去扫记录（本例只有 2 处），
> `bloat` 直接按记录标记扫，因此能覆盖全部 26,503 条。

### 1.3 「一条指令」的定义

两侧都是**静态条数**（循环体只算一次，不含元数据）：

- **源侧**：`ir::build(&native.patched_code(), wave64, vgprs)` 解出的程序里每个 `ir::Inst` 算一条。
  这就是翻译器眼里的源程序（与 `victory translate` 报告的 `c_total` 同一个口径）。它不含
  `s_waitcnt`/`s_nop`/`s_clause` 这类被 IR 折进相邻指令的东西（本例 1,415 条反汇编指令里 82 条
  `s_waitcnt`、8 条 `s_nop` 不在计数内），因此分母没有被「调度指令」灌水：源侧 96.5% 是
  ALU/内存/控制流（§3.3）。
- **发出侧**：`emit::census` 的 `total` + `blocks`。`total` 是模块基本块里的指令，`blocks` 是每个基本块
  的那一条终结符（`br`/`ret`）。两者相加 = **dxc 反汇编写出来的指令条数**（§2 逐个对过）。
  `guard_select`/`clamp`/`loop_counter` 是给已有指令打的标记，不重复计入。

### 1.4 分类

| 类别 | 源侧（`Fields`） | DXIL 侧（census kind） |
|---|---|---|
| ALU | `Valu`（VOP1/2/C/3/3P、SDWA、DPP）+ `Sop`（SOP1/2/C/K） | `arith` `math_call` `cast` `bitcast` `select` `extract` |
| 内存/采样 | `Smem`（s_load）+ `Buffer`/`Flat`（MUBUF/MTBUF/FLAT）+ `Image`（image_*）+ `Ds`（LDS） | `buffer_load` `cbuffer_load` `texture_read` `lds_load` `buffer_store` `lds_store` `atomic` `handle` `annotate` `dimensions` `gep` |
| 控制流 | 分支：`s_branch` `s_cbranch_*` `s_setpc_b64` `s_swappc_b64` | 块终结符（`blocks`）+ `phi` |
| 其它 | `Vintrp`（插值）+ `Exp`（导出）+ 等待/nop/endpgm/barrier | `barrier` `wave_op` `io_other` |

---

## 2. 校核：这组数是怎么信的

三条独立对账，全部对上：

1. **对 dxc 反汇编**。把 12 个发出的容器交给 `dxc -dumpbin`，数正文里的指令（含 `ret`/`br`，含无返回值的
   `call void`）：`[3,4,4,5,5,7,9,9,9,9,21,70]`。`emit::census` 的 `total+blocks` 是同一串
   `[3,4,4,5,5,7,9,9,9,9,21,70]`。**逐个相同**。
2. **对生产的 census**（`victory translate` 的 `VICTORY_SHADER_CENSUS`）。同一批程序两侧逐程序比：
   - 游戏 exe 的 12 个程序：ISA 合计 102、DXIL 合计 155，两侧相同；
   - 从 `shaders.rpf` 按大小抽的 10 个程序（含 40,049 / 42,224 条 ISA 的 RT 阴影 compute）：
     `(ISA, DXIL)` 十对**逐对相同**（`(1,1) (39,45) (272,507) (288,794) (1402,3906) (3703,9348)
     (19474,51096) (19934,51838) (40049,126881) (42224,133095)`），合计 127,386 / 377,511 两侧相同。
3. 因此表里的「DXIL 条数」不是估算值，就是那个模块里的指令数。

---

## 3. 实测数字

### 3.1 总体分布（25,694 个程序）

| 项 | 值 |
|---|---|
| 源 ISA 指令合计 | **40,561,549** |
| 发出的 DXIL 指令合计 | **101,541,689** |
| 合计比值（DXIL/ISA） | **2.503** |
| 每程序比值：中位 | **2.43** |
| p25 / p75 | 2.09 / 2.71 |
| p10 / **p90** | 1.74 / **3.03** |
| p99 | 6.14 |
| 最大 | **10.50** |
| 最小 | 0.002（14 个代码段大部分执行不到的程序，见 §3.7 注；计入它们只会让比值**偏低**） |
| 均值 | 2.45 |

去掉那 14 个（占 ISA 0.6%）：合计比值 2.518、中位 2.43 —— 结论不动。

### 3.2 前 30 名（按比值）

| # | 程序（截断） | 阶段 | wave | ISA | DXIL | 比值 |
|---|---|---|---|---|---|---|
| 1 | `VBatchPosition3dVertexCxformAcEAlpha_79e34b63…` | vs | 64 | 36 | 378 | 10.50 |
| 2 | `VBatchPosition3dVertexCxformEAlpha_79e34b63_…` | vs | 64 | 36 | 378 | 10.50 |
| 3 | `VBatchPosition3dTexTGCxformAcEAlphaGradientMask…` | vs | 64 | 60 | 626 | 10.43 |
| 4 | `VBatchPosition3dTexTGCxformEAlphaGradientMask_…` | vs | 64 | 60 | 626 | 10.43 |
| 5 | `VBatchPosition3dTexTGTexTGCxformAc_a55ff8b6_W…` | vs | 64 | 56 | 583 | 10.41 |
| 6 | `VBatchPosition3dTexTGTexTGCxform_a55ff8b6_Wrap…` | vs | 64 | 56 | 583 | 10.41 |
| 7 | `VBatchPosition3dTexTGVertexCxformAcGradientMask…` | vs | 64 | 61 | 634 | 10.39 |
| 8 | `VBatchPosition3dTexTGVertexCxformGradientMask_…` | vs | 64 | 61 | 634 | 10.39 |
| 9 | `VBatchPosition3dTexTGTexTGCxformAcGradientMask…` | vs | 64 | 73 | 732 | 10.03 |
| 10 | `VBatchPosition3dTexTGTexTGCxformGradientMask_f…` | vs | 64 | 73 | 732 | 10.03 |
| 11 | `VBatchTexTGCxformAcEAlphaGradientMask_2c2c735c…` | vs | 64 | 48 | 479 | 9.98 |
| 12 | `VBatchTexTGCxformAcEAlphaGradientMask_5c07e34d…` | vs | 64 | 48 | 479 | 9.98 |
| 13 | `VBatchTexTGCxformEAlphaGradientMask_5c07e34d_…` | vs | 64 | 48 | 479 | 9.98 |
| 14 | `VBatchTexTGTexTGCxformAc_cab07bdb_Wrapped` | vs | 64 | 48 | 479 | 9.98 |
| 15 | `VBatchTexTGTexTGCxformAc_fc77e51d_Wrapped` | vs | 64 | 48 | 479 | 9.98 |
| 16 | `VBatchTexTGTexTGCxformAc_fdc369fb_Wrapped` | vs | 64 | 48 | 479 | 9.98 |
| 17 | `VBatchTexTGTexTGCxform_cab07bdb_Wrapped` | vs | 64 | 48 | 479 | 9.98 |
| 18 | `VBatchTexTGTexTGCxform_fc77e51d_Wrapped` | vs | 64 | 48 | 479 | 9.98 |
| 19 | `VBatchTexTGTexTGCxform_fdc369fb_Wrapped` | vs | 64 | 48 | 479 | 9.98 |
| 20 | `VBatchPosition3dVertexCxformAcEAlphaGradientMas…` | vs | 64 | 53 | 528 | 9.96 |
| 21 | `VBatchPosition3dVertexCxformEAlphaGradientMask_…` | vs | 64 | 53 | 528 | 9.96 |
| 22 | `VBatchTexTGVertexCxformAcGradientMask_5c07e34d…` | vs | 64 | 49 | 487 | 9.94 |
| 23 | `VBatchTexTGVertexCxformGradientMask_5c07e34d_…` | vs | 64 | 49 | 487 | 9.94 |
| 24 | `VBatchPosition3dTexTGCxformAcEAlpha_d93b1645_W…` | vs | 64 | 48 | 477 | 9.94 |
| 25 | `VBatchPosition3dTexTGCxformEAlpha_d93b1645_Wr…` | vs | 64 | 48 | 477 | 9.94 |
| 26 | `VBatchTexTGTexTGCxformAcGradientMask_ea99e083_…` | vs | 64 | 59 | 585 | 9.92 |
| 27 | `VBatchTexTGTexTGCxformGradientMask_ea99e083_W…` | vs | 64 | 59 | 585 | 9.92 |
| 28 | `VBatchPosition3dTexTGVertexCxformAc_d93b1645_W…` | vs | 64 | 49 | 485 | 9.90 |
| 29 | `VBatchPosition3dTexTGVertexCxform_d93b1645_Wra…` | vs | 64 | 49 | 485 | 9.90 |
| 30 | `compute_graph_ops:CS_ClampOperation_250fcef7_…` | cs | 64 | 23 | 227 | 9.87 |

**这张表要横着看**：29/30 是 UI/2D 批次顶点着色器（Scaleform 那类 `VBatch*`），源程序只有 36–73 条指令。
放大来自**固定开销**（每输出属性的打包/解包、导出路径），不是「大程序被拆坏」。它们每次绘制的工作量很小，
对帧时贡献有限（见 §3.7 的绝对量排序）。

### 3.3 按类别拆（全语料）

| 类别 | 源 ISA | 占源 | DXIL | 占发出 | DXIL/ISA | 占**放大量** |
|---|---|---|---|---|---|---|
| **ALU** | 34,871,694 | 85.97% | 87,305,057 | 85.98% | **2.50** | **86%** |
| 内存/采样 | 3,920,103 | 9.66% | 5,902,142 | 5.81% | **1.51** | 3% |
| 控制流 | 1,334,079 | 3.29% | 7,146,208 | 7.04% | **5.36** | 10% |
| 其它（插值/导出/等待） | 435,673 | 1.07% | 1,188,282 | 1.17% | 2.73 | 1% |
| **合计** | **40,561,549** | 100% | **101,541,689** | 100% | **2.50** | 100% |

（放大量 = DXIL − ISA = 60,980,140 条。）

两个结构性事实：

1. **形状几乎不变**：两侧都是 86% ALU。翻译是一次**均匀的 2.5 倍放大**，不是某一类畸形膨胀。
2. **内存/采样是唯一比整体便宜的类别（1.51 倍）**，而且它占发出指令的份额从 9.66% 降到 5.81%。
   描述符/handle 那套机制（`handle`+`annotate`+`dimensions`+`gep`）合计只有 1.9% 的 DXIL 指令。

源侧细分（供核对）：

| 源 | 条数 | 占源 |
|---|---|---|
| VALU | 28,610,221 | 70.54% |
| SOP（标量 ALU） | 6,261,473 | 15.44% |
| s_load（SMEM） | 2,643,269 | 6.52% |
| 分支 | 1,334,079 | 3.29% |
| buffer/flat | 717,940 | 1.77% |
| image（采样） | 437,499 | 1.08% |
| v_interp | 243,334 | 0.60% |
| exp（导出） | 132,671 | 0.33% |
| LDS | 121,395 | 0.30% |
| 等待/nop/endpgm/barrier | 59,668 | 0.15% |

### 3.4 发出侧按 kind（全语料）

| kind | 条数 | 占 DXIL |
|---|---|---|
| `arith` | 44,559,397 | 43.88% |
| `select` | 11,945,443 | 11.76% |
| `bitcast` | 11,742,585 | 11.56% |
| `math_call` | 11,237,665 | 11.07% |
| `extract` | 6,242,440 | 6.15% |
| `phi` | 3,943,743 | 3.88% |
| `buffer_load` | 2,890,473 | 2.85% |
| `cast` | 1,577,527 | 1.55% |
| `annotate` | 961,988 | 0.95% |
| `handle` | 928,071 | 0.91% |
| `io_other` | 824,100 | 0.81% |
| `cbuffer_load` | 576,211 | 0.57% |
| `texture_read` | 424,127 | 0.42% |
| `wave_op` | 363,561 | 0.36% |
| 其余（buffer_store 32,258 / gep 30,747 / lds_load 19,866 / dimensions 14,254 / lds_store 13,818 / atomic 10,329 / barrier 621） | 121,893 | 0.12% |
| 块终结符（`blocks`，本表按定义不计入 kind） | 3,202,465 | 3.15% |
| `guard_select` / `clamp` / `loop_counter` | **0 / 0 / 0** | — |

最后一行值得注意：census 专门为「守卫 select / 索引钳位 / 循环计数」打的三个标记，在这 25,694 个程序里
**一次都没出现**。也就是说，本文量到的 2.5 倍**不是**那套保护机器造成的，是普通指令的逐条展开。

### 3.5 按阶段

| 阶段 | 程序数 | 源 ISA | DXIL | 比值 | 中位 | p90 |
|---|---|---|---|---|---|---|
| vs | 2,191 | 887,465 | 2,391,842 | **2.70** | 2.76 | 6.70 |
| ps | 12,056 | 17,486,227 | 41,798,300 | **2.39** | 2.23 | 2.56 |
| cs | 2,682 | 14,241,177 | 36,250,189 | **2.55** | 2.52 | 2.90 |
| ms | 8,765 | 7,946,680 | 21,101,358 | **2.66** | 2.70 | 3.16 |

像素着色器最省（2.39），顶点最贵（2.70，被 `VBatch*` 那一族拉起；VS 的 p90 6.70 就是证据）。

### 3.6 体量 vs 比值

| 源 ISA 条数 | 程序数 | 源合计 | DXIL 合计 | 合计比值 | 中位 |
|---|---|---|---|---|---|
| 0–16 | 695 | 4,953 | 7,965 | 1.61 | 1.12 |
| 16–32 | 1,405 | 36,972 | 74,774 | 2.02 | 1.61 |
| 32–64 | 1,989 | 94,122 | 237,822 | 2.53 | 1.91 |
| 64–128 | 1,563 | 141,336 | 306,993 | 2.17 | 1.89 |
| 128–256 | 2,357 | 454,983 | 1,045,336 | 2.30 | 2.09 |
| 256–512 | 3,556 | 1,370,325 | 3,554,248 | 2.59 | 2.67 |
| 512–1024 | 5,882 | 4,195,875 | 11,289,719 | 2.69 | 2.70 |
| 1024–4096 | 5,235 | 10,901,914 | 26,645,596 | 2.44 | 2.46 |
| ≥4096 | 3,012 | 23,361,069 | 58,379,236 | 2.50 | 2.43 |

**3,012 个程序（12%）装着 58% 的源指令，比值正好 2.50。** 真正决定帧时的是这一档，而它就在总体水平上。

### 3.7 绝对放大量最大的是谁

| 程序 | 阶段 | ISA | DXIL | 放大量 | 比值 |
|---|---|---|---|---|---|
| `rtdirectionalshadows:CS_RTShadowTrace32TemporalHQ_…` | cs | 42,224 | 133,095 | +90,871 | 3.15 |
| `rtdirectionalshadows:CS_RTShadowTrace32TemporalHQ_…` | cs | 40,940 | 129,489 | +88,549 | 3.16 |
| `rtdirectionalshadows:CS_RTShadowTrace32HQ_Tiled_…` | cs | 40,049 | 126,881 | +86,832 | 3.17 |
| `rtdirectionalshadows:CS_RTShadowTrace32TemporalHQ_…` | cs | 28,550 | 83,866 | +55,316 | 2.94 |
| `rtdirectionalshadows:CS_RTShadowTrace32TemporalHQ_…` | cs | 24,137 | 73,583 | +49,446 | 3.05 |
| …（前 10 全是 RT 阴影 / RT 反射 compute） | | | | | 2.6–3.2 |

> **§3.1 最小值的注**：14 个程序（`ptfx_PS_Transmission*`、`indirect_diffuse_lighting:CS_*`、
> `CS_TrailMapResetIndirectArgs`）的比值 < 0.5，其中 5 个约 1,300 条 ISA 只发出 4 条 DXIL。
> 查过其中一个：代码段开头是 `s_mov_b64 s[80:81], exec; s_wqm_b64 exec, exec;
> s_andn2_b64 s[80:81], s[80:81], exec; s_cbranch_scc0 <接近段尾>`，按 GFX10 语义
> `exec ⊆ WQM(exec)` ⇒ 结果恒 0 ⇒ SCC=0 ⇒ 分支恒跳，之后约 1,800 条指令执行不到；
> `victory translate` 对同一容器给出同样的 census（`total=1`）。所以这不是量错，是**分母里含死代码**，
> 只会让比值偏低（保守）。合计影响 0.6% 的 ISA 与 0.015 的比值。

---

## 4. 回答：「翻译后是否是 5 倍（或几倍）的活」

**不是 5 倍。按指令条数是 2.50 倍**（中位 2.43、p90 3.03、最大 10.50）。

| 层 | 倍数 | 来源 |
|---|---|---|
| 每条 shader 调用的指令数（静态，实测） | **2.50×** | 本文 |
| 扣掉机器码里通常会消失的三类（`bitcast`+`phi`+`extract` = 21.6% 的 DXIL） | **1.96×** | 本文算式（§6） |
| 每 draw 卡上时间 | 7.3× | 19.8 µs/draw ÷ (9.5 µs/draw ÷ 3.5) —— 旧的推断，不是本文量的 |
| **其中能用 2.5× 指令数解释的** | **≈2.5×（约 6.8 µs/draw）** | 推断（§6） |

「5 倍」这个数只出现在**最小的那批 UI 顶点着色器**上（36 条 → 378 条，10.5 倍）：那是固定开销摊在
极小程序上的结果，条数少、每次绘制的活也少。用中位、用合计、用「装着 58% 工作量的 ≥4096 条那一档」，
都是 **2.4–2.5 倍**。

---

## 5. 若要修，先修哪一类

**先修 ALU 代码生成，不是描述符/采样路径。** 依据：

| 放大量来源 | 占放大量 | 结论 |
|---|---|---|
| ALU | **86%**（52.4M 条） | 唯一值得动的地方 |
| 控制流 | 10%（5.8M 条） | 比值 5.36 最高，但源侧只占 3.3%，绝对值小 |
| 内存/采样 | 3%（2.0M 条） | 1.51 倍，已经比整体便宜；`texture_read` 对源 `image` 几乎 1:1（424,127 vs 437,499） |
| 其它 | 1% | 忽略 |

ALU 内部按可省的条数排序（全语料）：

| kind | 条数 | 占 DXIL | 性质 | 可修性 |
|---|---|---|---|---|
| `arith` | 44.6M | 43.9% | 源 ALU 只有 34.9M 条，光 `arith` 就比它多 9.7M | 单条 VALU 被拆成多条（VOP3P/SDWA/omod/clamp/f16 等），要逐条对着 lowering 看 |
| `select` | 11.9M | 11.8% | console 用 EXEC 掩码免费实现逐 lane 谓词，我们发成 `select` | 只在整波一致的条件上能换成分支；多数是形态代价 |
| `bitcast` | 11.7M | 11.6% | 纯类型表示开销（f32↔u32、f16 打包、unorm 转换） | **最容易**：保持值在 console 的类型里，少来回转 |
| `math_call` | 11.2M | 11.1% | `dx.op.*` 数学调用，多数 1:1，少数展开 | 中 |
| `extract` | 6.2M | 6.1% | 从向量/打包值里取分量 | 跟 `bitcast` 一起修（表示层） |

所以排序是：**① `bitcast`+`extract`（17.9M 条，17.6%，纯表示开销）→ ② `arith`（对着 VALU 的
多指令展开逐类看）→ ③ `select`**。控制流（`phi`）顺手看，别单独开线。

但请看下一节：**这条线最多值 ~6.8 µs/draw，而且要先证明 §6 的折算假设**。以 60 fps 为目标时，
它不是第一杠杆。

---

## 6. 推断（标明是推断）

**6.1 机器码层面的倍数大概在 1.96–2.5 之间。**
`bitcast`（11.6%）、`phi`（3.9%）、`extract`（6.1%）在驱动后端里大多会变成寄存器改名/移动或直接消失，
合计 21.6%；`math_call`（11.1%）里 `sin`/`cos`/`rcp`/`sqrt` 这类会展开成几条。两边方向相反，
所以 1.96 是**下界**，2.50 是 DXIL 条数的**上界**。

**6.2 波形宽度不额外加倍数（这是唯一能把 2.5 变成 5 的机制，必须先确认）。**
语料里 89.7% 的程序是 wave64（2,654 个 wave32 / 23,040 个 wave64），wave32 与 wave64 的比值分别
2.54 / 2.48 —— 翻译行为本身与波形无关。真正的问题是「1 条 wave64 指令算几个 issue」：
RDNA/RDNA2 每个 CU 是 2×SIMD32（[AMD RDNA 白皮书](https://www.amd.com/system/files/documents/rdna-whitepaper.pdf)），
wave64 的 VALU 占 2 个 issue slot。按每 64 lane 的工作算：
console 一次 wave64 = 2 个 slot × N 条，主机两次 wave32 = 2 × N' 条 = 2 × 2.5N。**2 消掉，还是 2.5 倍。**
反过来说：**如果** Series X 的 VALU 是 64 宽（一条 wave64 只占 1 slot），主机这边每 64 lane 就要
2 × 2.5N = **5.0N** —— 5 倍就在那里。这是本文唯一支持「5 倍」的机制，也是下一条要验证的东西。

**6.3 每 draw 19.8 µs 的账（强假设，仅供排序）。**
把「本卡算力约为 Series X 的 3.5 倍」直接线性外推：应然 9.5 / 3.5 = 2.7 µs/draw；实测 19.8 µs/draw = 7.3 倍。
其中 shader 指令数 2.5 倍 → 6.8 µs/draw，**剩 13 µs/draw（66%）不在指令条数里**。
（假设：卡上时间随 ALU 吞吐线性缩放。带宽、延迟、占用率都不随算力等比放大，所以这个折算只能用来排序，
不能当作结论。）

**6.4 结论**：翻译膨胀解释了每 draw 差距的**约三分之一**；把 shader 指令数压一半，乐观估计省
3–4 µs/draw，而卡上现在是 19.8 µs/draw、帧预算 16.7 ms —— 值得做，但不该排在「卡上时间被谁吃掉」
（`gpu-why.md` §2.2：时间摊在每帧约 200 条管线上，顶条 10%）和占用率/延迟之前。

---

## 7. 仍需验证

1. **Series X 的 VALU 宽度**：决定 §6.2 是 2.5 还是 5.0。可查 AMD RDNA2 的 ISA 文档/微架构手册，
   或用一条已知 wave64 的 shader 在两边做同工作量的时间对比。
2. **机器码条数**：DXIL → 驱动 SASS。用 PIX/AMD 工具抓一帧，数同一管线的指令条数，与本文的 DXIL 条数对。
   这同时能验证 §6.1 的「消失/展开」假设。
3. **动态条数**：本文是静态。循环 trip count、提前退出、发散都会改动态比值。可在
   `docs/victory2/gpu-why.md` 的逐管线卡上时间里挑 3–5 条管线，用「卡上时间 ÷ 线程数 ÷ 静态条数」
   得到每条的周期数，看是否与 2.5 倍一致。
4. **寄存器压力与占用率**：发出模块的 VGPR 数没量。2.5 倍指令数通常伴随更高的寄存器压力，
   而占用率下降对卡上时间的影响可能远大于指令数本身。这是 13 µs 里最可能的大头。
5. **语料代表性**：`shaders.rpf` 是发行包里全部 shader（26,503 条记录）。但
   ① 帧里真正跑的管线只是其中一部分（`docs/victory2/gpu-why.md` §2.2 的 200 条/帧），
   ② geometry 阶段程序默认不选（`VICTORY_GS` 关）没量到，
   ③ wave64 compute 的 `VICTORY_HOST_WAVE=32` 重试路径（`ir::without_early_outs`）会让同一个程序
   发出不止一个模块，本文取的是最终那个（`census::take` 按模块哈希匹配）。
6. **那 14 个「发出 4 条指令」的程序**：需要确认源程序的正文是否真的执行不到（§3.7 注）。
   若不是，那是一个**翻译把活丢掉**的真问题，与本任务无关但比膨胀严重。

---

## 8. 复现与产物

```powershell
# 报告（前 30 + 分布 + 类别 + kind + 阶段）
E:\vt-cfd\release\examples\bloat.exe <archive> --top 30
# 逐程序 TSV（本文全部表格的来源：name/stage/wave/hash/isa_*/dxil_*/ratio）
E:\vt-cfd\release\examples\bloat.exe <archive> --tsv bloat.tsv
# 单元测试
cargo test -p victory-shader bloat
```

本轮的原始文件在 `E:\destop\test\gt6\vt-tmp\`：`bloat-shaders.log`（完整报告）、
`bloat-shaders.tsv`（25,694 行）、`census-sample.txt` / `sample.tsv`（§2 的对账样本）。

工具不参与生产：`bloat` 是 example，`census::force()` 默认关，`VICTORY_SHADER_CENSUS` 的行为一字未改。

## 9. 核查：那 10 个「上千条 ISA 只发出 4 条 DXIL」的程序（t14）

§3.1 的注里 14 个比值 < 0.5 的程序，实际只有 **10 个**是 `dxil = 4`，且全是
`ptfx_PS_Transmission*`；另外 4 个（`indirect_diffuse_lighting:CS_ScreenProbes_*` 与
`CS_TrailMapResetIndirectArgs`）是 0.17–0.47，不是 4 条。本节的判定只针对那 10 个。

工具：`crates/victory-shader/examples/one.rs`（新，离线）：按名字找容器 → 打原始 code 字
（供第二个解码器核对我们）→ 打我们的解码 → 打 IR 的块与出口 → 可选写出 DXIL 给
`dxc -dumpbin`。

### 9.1 实测

**入口那 6 条**（`ptfx_PS_Transmission_aba1527f_Wrapped`，isa=976、dxil=4、5,632 B）：

```
001c s_mov_b64   s[76:77], exec      becc047e
0020 s_wqm_b64   exec, exec          befe0a7e
0024 s_mov_b32   …（导出格式补丁）     be86030b
0028 s_mov_b32   …（导出格式补丁）     bece0309
002c s_andn2_b64 s[76:77], s[76:77], exec   8acc7e4c
0030 s_cbranch_scc0 <block 62>       bf840513
```

操作数按本仓自己的字段位置解（`gfx10/fields.rs`：SOP2 的 src0 取 `w0 & 0xFF`、src1 取
`w0 >> 8 & 0xFF`）：`8acc7e4c` ⇒ sdst = 0x4c = 76、src0 = 0x4c = 76、src1 = 0x7e = 126(exec)。
于是 `s[76:77] = 原 exec & ~WQM(exec)`。**WQM 只会加 lane，所以这个值恒为 0** ⇒ SCC=0 ⇒
`s_cbranch_scc0` **恒跳**到 block 62。

**block 62（跳转目标）只有 4 条**：`s_and_b64`、`s_mov_b64`、`exp`、`s_endpgm` —— 出口是
`End`，不导出任何颜色（`s_and_b64` 把 exec 清零，`exp` 没有活 lane）。**block 1–61 在这条
边下不可达**。

**我们的 IR 仍然完整**：65 个块、976 条指令、**3 条 `exp`**，块 0 是
`Branch { taken: 62, not_taken: 1 }`。

**我们发出的模块**（`dxc -dumpbin`，5,340 B）只有 4 条：

```llvm
define void @main() {
  br label %1
; <label>:1
  br label %2
; <label>:2
  call void @dx.op.discard(i32 82, i1 true)  ; Discard(condition)
  ret void
}
```

### 9.2 判定：**死代码**，不是翻译丢了正文

- ISA 侧：入口分支在 `exec ⊆ WQM(exec)` 下恒跳（上一条），可达代码只有 block 62 的 4 条；
  其余 970 条在任何输入下都执行不到。
- 我们发出的 4 条，正是这条可达路径的翻译结果，**不是把 976 条压成了 4 条**：
  IR 里有全部 976 条（说明翻译器读完了、也没有丢），模块里只留可达路径。
- 因此 §3.1 的分母确实含死代码，比值偏低是**保守偏差**，不是正确性缺陷。
- trans-bloat 在 §3.1 的注里读出的操作数顺序（`s[80:81] & ~exec`）与本节按字段位置算出
  的一致结论（恒 0），只是他写的寄存器号不同（不同变体）；**结论相同**。

### 9.3 一处仍要看的差异（不是丢正文，但不等于等价）

console 的可达路径是「exec 清零 → `exp` 什么都不写 → `s_endpgm`」，**没有 discard**；我们发
的是 `dx.op.discard(true)`。颜色上两者都是「不写」，但 **discard 会连带抑制深度/模板写入**，
console 那条不会。这 10 个程序都是像素着色器、导出 3 个 RT、无颜色输出，是否影响画面取决于
标题给它们设的深度状态，本节没有测。若这 10 个变体真的被画到，这是**需要另开任务**确认的一
条语义差异；它不影响「死代码」的判定。

### 9.4 全库扫描（同一方法）

`bloat-shaders.tsv` 25,694 行，按 `dxil_total / isa_total`：

| 阈值 | 程序数 | 名单 |
|---|---|---|
| < 0.05 | **10** | 全是 `ptfx_PS_Transmission*`（isa 976–1,730、dxil 恒 4），即本节这 10 个 |
| 0.05–0.5 | 4 | `indirect_diffuse_lighting:CS_ScreenProbes_ActivateProbesTarget_534f271`（85,104 → 14,186，0.167）、`…ActivateProbes_9083c094`（85,481 → 14,755，0.173）、`…ActivateRays_d60186e6`（66,501 → 15,105，0.227）、`trailmapCompute:CS_TrailMapResetIndirectArgs_a432086b`（30 → 14，0.467） |

除这 14 个外没有别的程序落在 0.5 以下。0.05–0.5 那 4 个**没有做 ISA 控制流核查**（不在本次
判据内），它们是否也含大片不可达代码未测；`CS_TrailMapResetIndirectArgs` 只有 30 条 ISA，
比值高是固定开销，不是缩放问题。

### 9.5 仍需验证

1. 9.3 的 `discard` 与「清空 exec 的 exp」在深度/模板上是否等价（要真机与画质）。
2. 0.05–0.5 的 3 个 `CS_ScreenProbes_*`（6.6–8.5 万条 ISA）里有多少是不可达代码：同一工
   具读入口即可，本节没做。
3. 本节逐个反汇编的只有 isa=976 这个变体；抽样另 2 个（isa=1,314、1,723）入口**同构**：
   `s_mov_b64 s[80:81], exec; s_wqm_b64 exec, exec; s_andn2_b64 s[80:81], s[80:81], exec;
   s_cbranch_scc0` —— 只是保存 exec 的寄存器对从 s[76:77] 换成 s[80:81]，恒 0 的推导不变
   （这正是 §3.1 注里 trans-bloat 看到的寄存器号）。其余 8 个没有逐个核对。
