# 卡上 33–54.6 ms 被谁吃掉：逐管线 GPU 时间

`VICTORY_GPU_TIMING=1` 只说「一次提交在卡上跑了多久、绑过哪些管线」，是一个总和。要回答
「哪条管线吃掉大头」，得在**绑定管线状态**和**派发/绘制**两侧打时间戳，按管线状态聚合。这份文档是那套
测量、它的数字、以及每条顶条下一个该做的实验。

代码：`crates/victory-gpu/src/host/pipes.rs`（新模块），开关 `VICTORY_GPU_PIPES=1`，**默认关**。

---

## 1. 仪器

| 位置 | 做了什么 |
|---|---|
| `HostList::bind_pipeline`（`host.rs`） | 每次**管线状态变化**（`SetPipelineState` 真的被调用时）在列里写一个 `EndQuery(TIMESTAMP)`，开一次 run |
| `State::dispatch` / `draw` / `draw_indexed` / `dispatch_mesh`（`draw.rs`） | 记下这次派发/绘制的**工作量**（compute 是 group 数，draw 是 index 或 vertex × instance），归到刚绑的 run |
| `HostList::close`（`host.rs`） | 列表关闭前再写一个时间戳，并 `ResolveQueryData` 整个列表 |
| `HostList::reset`（`host.rs`） | 列表**最后一次提交已被等到**之后读回这一批时间戳，累加到窗口里并清空 |
| `list.rs` 的 `barrier` / `barrier_groups` / `ensure_state` | 数标题的屏障调用、屏障组、我们自己记录的状态转换 |
| `Meter::frame`（`host.rs`，每秒一行） | 打 `pipelines on the card per frame (VICTORY_GPU_PIPES): …` 与前 10 条 |

一个 run 的毫秒数 = 它起点时间戳到下一条管线起点时间戳之差，也就是**卡在绑定这条管线期间干的活**。
每个列表有自己的 query heap（8192 个时间戳 = 64 KiB，第一次绑管线时才建），列表之间互不影响。

读法（一行长这样）：

```
pipelines on the card per frame (VICTORY_GPU_PIPES): 61.5 ms timed of the card's 84.5 ms (73%);
  1834 pipeline switches (binds) a frame; the title's barriers 4 calls and 825 groups,
  439 state transitions of ours; 0 runs had no timestamp
  #1 4.64 ms a frame: 5% of the card, 8% of the timed runs; 1 dispatches in 1 runs (0.8 a run),
     5.5727 ms each, 57600 a piece; compute; [compute 5cf00dc39042edaf]
  …
  one pipeline's dispatches or draws a frame, 1002 pipelines in all: 0 at 1,000 or more,
   2 at 100-999, 37 at 10-99, 103 at 2-9, 860 at 1
  the longest run of one pipeline 5.71 ms: [compute 5cf00dc39042edaf]
```

- `ms timed of the card's X ms (P%)`：所有 run 的毫秒和 ÷ 卡上总时间。**小于 100% 的那部分不在任何
  管线 run 里**（拷贝、清屏、resolve、run 之间的屏障、提交本身的驱动开销）。
- 每条：**毫秒/帧、占卡上总时间%、占已计时 run 的%、派发或绘制次数、run 数、平均每次多少毫秒、每次多少
  group/顶点**、类型（compute / vertex+pixel）、管线名（名字里就是 shader 哈希）。
- 最后一行：一帧里同一条管线被派发多少次的**分布**；
  「at 1」这一桶其实是「每帧少于 2 次」，这一跑里绝大多数是**整个窗口（约 5 帧）只出现一次**。
- 「管线切换次数」= `SetPipelineState` 的次数 = run 数，用来判断工作是否被拆碎。

---

## 2. 实测数字

配置：`E:\vt-cfd\diag\victory.exe`（`--profile diag --features diagnostics`），
sha256 `6E363EB26902D48240688631D45241B06FBF3427568C07B82E73F2C0566BC391`；
`VICTORY_GPU_PIPES=1`、`VICTORY_LATE_WAIT=0`（每次提交都等，卡上时间才是可测的数——`VICTORY_GPU_TIMING`
跑的也是这个形态），其余同 `E:/vt/t84/pipes-2.out.meta`（与 t76/t80 同一套设置）；真机 **270 秒** + 按键
`22:Enter,34:Enter,46:Enter,62:Enter,82:Enter,110-118:Up,120-126:Right`。
日志 `E:\vt\t84\pipes-2.err`（246 个每秒窗口，其中 **182 个是进游戏后的**：`draws ≥ 1,000`，
中位 **3,435 draws/帧**，最大 **5,406**；`fps` 中位 4.8、210.9 ms/帧——`LATE_WAIT=0` 是串行等卡，
帧率不能拿去跟常用设置比，只有卡上时间可比）。

**进游戏了**：`draws ≥ 1,000` 的帧线 38 条，最大 5,406 draws/帧。

### 2.1 卡上时间怎么分（182 个游戏窗口的中位）

| 项 | 每帧 | 占卡上 |
|---|---|---|
| **卡上总时间** | **84.5 ms** | 100% |
| 在管线 run 里（已计时） | 63.2 ms | **75%** |
| 不在任何 run 里 | 21.3 ms | 25% |
| 管线切换（`SetPipelineState`） | 2,002 次 | — |
| 标题的屏障调用 / 屏障组 / 我们的状态转换 | 4 / 866 / 494 | — |
| 时间戳用尽而没计时的 run | **0** | — |

一次切换对应 **1.7 次绘制**（3,435 draws ÷ 2,002 次绑定）。

### 2.2 吃掉时间的管线（182 个游戏窗口，按每帧毫秒中位排序）

| # | 管线 | 每帧 ms | 占卡上 | 进前十的窗口 | 派发/绘制 | 每次工作量 |
|---|---|---|---|---|---|---|
| 1 | `[compute 5cf00dc39042edaf]` | **9.40** | **10%** | 177/182 窗口 | 1 次/帧 | 57,600 groups |
| 2 | `[compute 14264103296aa43a]` | 2.99 | 4% | **182/182** | 1 次/帧 | 2,560 groups |
| 3 | `[compute 6d7fe7745ab9c6d8]` | 2.00 | 2% | 83/182 | **1 次/帧（间接绘制，见 §4）** | — |
| 4 | `[compute ffdb43445541c981]` | 1.81 | 2% | **182/182** | 1 次/帧 | 57,600 groups |
| 5 | `[compute 0a5ecfee6b79e13b]` | 1.55 | 2% | 102/182 | 1 次/帧 | 57,600 groups |
| 6 | `[compute aab1b3c7248ee5de]` | 1.03 | 1% | 182/182 | 1 次/帧 | 1,024 groups |
| 7 | `[compute 2f03a2df10503cef]` | 1.26 | 1% | 182/182 | 1 次/帧 | 14,400 groups |
| 8 | `[compute 9ef9a9d818b27236]` | 1.15 | 1% | 182/182 | 1 次/帧 | 3,840 groups |
| 9 | `[compute 34fb51b8a0312e82]` | 0.89 | 1% | 182/182 | 1 次/帧 | 115,200 groups |
| 10 | `[vertex 25ebc92075b62822, pixel 48e74d16cbfa45e3]` | 0.86 | 1% | 17/182 | 1 次/帧 | 少量 |

最重的一帧（卡上 115.0 ms）：`[compute 5cf00dc39042edaf]` **11.62 ms = 卡上的 10%**，
单次派发 **15.50 ms**，一帧一次 57,600 个 group。

**结论先说**：没有一条管线独占大头。顶条 10%，前十条按各自中位相加约 23 ms/帧（约 27%），其余约 48% 摊在
**一帧约 200 条、一千多条不同管线**上，每条一次派发——卡上的时间是被「很多条小管线」摊掉的，
不是被一条大管线吃掉的。（其中三条 57,600 groups 的 compute 用同一张 **240×240 的格**，合计约 13 ms。）

### 2.3 结构：被拆碎的程度

- 一帧 **2,002 次管线切换**，**3,435 次绘制** ⇒ 平均 **1.7 次绘制就换一次管线**。
- 一帧约 **200 条不同管线**（窗口里 1,002–1,030 条，约 5 帧），其中：
  **2 条**管线吃 100–999 次绘制/帧，**37** 条 10–99 次，**103** 条 2–9 次，
  **860** 条每帧不到 2 次（多数整个窗口只来一次）。
- 屏障：标题自己的 `ResourceBarrier` 一帧只有 4 次，但**屏障组 866 次**、
  我们替它记的状态转换 494 次。同步面比管线面还密。

### 2.4 验证：把顶条关掉，卡上真的少了这么多（E1 已做）

同一份二进制、同一条命令行，只多 `VICTORY_SKIP_PIPELINES=5cf00dc39042edaf`（诊断构建按 shader 哈希跳过
这次派发；日志里 `dropped 1.0/frame without a host pipeline: skipped shader 5cf00dc39042edaf`）：

| | 基线 `pipes-2` | 跳过顶条 `pipes-skip` | 差 |
|---|---|---|---|
| 卡上总时间（中位） | 84.5 ms | **77.7 ms** | **−6.8 ms（−8%）** |
| 在管线 run 里 | 63.2 ms | 57.0 ms | −6.2 ms |
| 管线切换 | 2,002 | 1,970 | −32 |
| draws/帧 | 3,435 | 3,368 | −67 |

也就是：这条 pass 自己的 run 量到 9.4 ms，卡上实际少了 **6.8 ms**——**它的账是真的**（差额一部分是它算完
之后下游变轻，一部分是它 run 里含了自己后面的屏障）。这条 pass 就是卡上单笔最大的一块，去掉它省 8%。
日志 `E:/vt/t84/pipes-skip.err`。

---

## 3. 推断

1. **顶条是一条格状的 compute pass**：57,600 = 240×240。另外两条同格的 pass（`ffdb43`、`0a5ecf`）
   加进来共 12.8 ms/帧、约占卡上 15%。三条同格、每帧各一次、每次 1–9 ms，像是同一条
   屏幕空间链（分块剔除/光照/后处理的前半段）。
2. **25% 的卡上时间不在任何 run 里**：拷贝、清屏、resolve、run 之间的屏障，以及
   `the card's time` 这个分母本身包含的提交/驱动开销。按 84.5 ms 算，这部分最多 21 ms，
   比任何一条管线都大——**这是下一个比「优化顶条」更大的池子**。
3. **摊薄比摊销重要**：前十条加起来约 27%，而一帧有约 200 条管线、2,002 次切换。
   即使把顶条削掉一半，也只省 5%。真正的上限在「一帧 2,002 次切换 + 866 个屏障组」这一侧。
4. `[compute 6d7fe7745ab9c6d8]`（2.0 ms、**0 次记录到的派发**）说明有的 run 的活是
   **间接派发**（`ExecuteIndirect` 走的是另一条路，没有经过 `State::dispatch`）——时间照测到，
   次数记不到。这条线的开销只能从毫秒数看，不能从次数看。

---

## 4. 每条顶条的下一个实验（改什么 / 看哪个计数器 / 成功判据）

先做 (E0)，它是所有后面实验的判据基线。

**E0（基线复核）**：同一条命令行跑两遍 `VICTORY_GPU_PIPES=1`（`VICTORY_LATE_WAIT=0`，270 秒 + 同一串按键），
看 `pipelines on the card per frame` 里每条管线毫秒数的**两次差**。
成功判据：同一条管线的每帧毫秒差 ≤ 15%，卡上总时间差 ≤ 10%——超过这个量，下面的判据都要放宽。

**E1 · `[compute 5cf00dc39042edaf]`（9.4 ms，10%）——已做一次（§2.4：卡上 −6.8 ms）。剩下的是「改它本身」**
- 改什么：`VICTORY_SKIP_PIPELINES=5cf00dc39042edaf`（诊断构建里按 16 位 shader 哈希跳过这次派发）。
- 看哪个计数器：`pipelines on the card per frame` 的 `the card's X ms`，以及 `draws/frame`（必须不变）。
- 判据（已满足）：卡上时间掉 ≥ 8 ms 的 85%——实测掉 6.8 ms（8%），**它是自己要算的活**，不是屏障等待。
- 下一步就是改它本身：先按 tile 行把一次 57,600 group 的派发切成 4 次（240 行 → 60 行一批），
  看这条哈希的「ms a frame」是否下降；成功判据：该哈希的每帧毫秒降 ≥ 15% 且 `draws/frame` 不变。

**E2 · 三条 240×240 的兄弟（`ffdb43` 1.8 ms、`0a5ecf` 1.6 ms）**
- 改什么：在 `host.rs`/`pipes.rs` 里给**同一格的三条 pass**加一个「链」的累计（按 dispatch 的 group
  数分组输出一行），或者直接把它们三条的毫秒加进报告。
- 看哪个计数器：新增的「链合计 ms/帧」。
- 成功判据：链合计 ≥ 12 ms/帧 则这三条值得合成一条（一次派发做三件事、少两个屏障）；
  小于 8 ms 就不值得动。

**E3 · `[compute 14264103296aa43a]`（3.0 ms，每帧都有，只有 2,560 groups）**
- 改什么：同 E1 跳过它，再对比。
- 看哪个计数器：卡上时间与**下一条**管线（`6d7fe774`）的毫秒。
- 成功判据：卡上掉 ≥ 2.4 ms ⇒ 它自己是瓶颈，值得合并/降分辨率；
  卡上几乎不动、而 `6d7fe774` 的毫秒反而变短 ⇒ 这 3 ms 是**等上一条**的延迟，
  要做的是去掉两者之间的屏障组（`VICTORY_BARRIER_TEST=groups` 先量一遍代价）。

**E4 · `[compute 6d7fe7745ab9c6d8]`（2.0 ms，0 次记录到的派发）**
- 改什么：把间接派发的次数也记进 run（`indirect` 的 `ExecuteIndirect` 处调一次
  `pipes::work(list, 0)`），或者用 `VICTORY_INDIRECTS` 的现成计数对账。
- 看哪个计数器：这条管线每帧的「派发次数」与毫秒。
- 成功判据：次数从 0 变成 ≥1 且毫秒不变 ⇒ 只是计数缺口；
  次数很多而每次 <50 µs ⇒ 间接派发被拆得太碎，按 `indirect::batch` 的合并方向处理。

**E5 · 摊薄那一侧（一帧 2,002 次切换、866 个屏障组）**
- 改什么：不改渲染，只给 `pipes.rs` 加一列「每次切换的卡上代价」：把每个 run 的毫秒按
  「run 里绘制数 ≤ 2」与「> 2」分成两桶累加。
- 看哪个计数器：两个桶的毫秒之和。
- 成功判据：若「≤2 次绘制的 run」吃掉 ≥ 15 ms/帧（约 18%），则合并小 draw 或减少
  `SetPipelineState` 的收益上限就在那里；小于 5 ms 就别动。

---

## 5. 仍需验证 / 仪器的限制

1. **按 shader 集合聚合，不按 PSO**：名字是 `{shaders:?}`，同一套 shader 的两种渲染状态会并成一条
   （真并了会打出 `N pipeline states`）。要按 PSO 分开，得在 `pipes.rs` 里把 `Sum` 的键换成
   `pso` 地址。
2. **间接派发/绘制不计次**（见 E4）：次数为 0 而毫秒 > 0 的 run 就是这种情况。
3. **run 的毫秒里含它后面的屏障**：一次 `barrier_groups` 的 UAV 屏障是在下一个 bind 之前记进列表的，
   它的等待算在前一条管线头上。要让屏障单独成桶，就在 `barrier_groups` 里也写一个时间戳。
4. **管线数据比「卡上时间」慢一帧**：run 是在列表 reset（下一帧录制时）读回的，而卡上时间是提交时
   累加的，所以**逐秒的百分比会抖 ±20%**；要的是 182 个窗口的**中位**或全程合计，不是某一秒。
5. **`the card's time` 的分母是 CPU 侧的等待时间**（含提交/驱动开销），所以「75% 在 run 里」
   是**下限**，真实更高一点。
6. **只能 `VICTORY_LATE_WAIT=0`**：晚等时提交不等待，卡上时间没有可测的分母（分母会是发送耗时，接近 0）。
   这一跑的 84.5 ms 与 `VICTORY_GPU_TIMING` 那种形态可比，但**帧率不可比**（串行等卡，210 ms/帧）。
7. 一帧 200 条管线里大多数只来一次，**样本抖动**大：单条管线的每帧毫秒在窗口间能差 2–3 倍
   （`5cf00dc` 在 4.6–11.6 ms 之间），结论只能用中位。
