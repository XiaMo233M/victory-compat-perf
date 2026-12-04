# 重写前快照（2026-12-04 14:01）

这个目录与两个 git 标签一起，把「决定重写」那一刻**完全固定**下来。
任何人拿到这两样，就能重建当时的全部代码、文档与测量结论。

## 一、两个标签

| 标签 | 指向 | 内容 |
|---|---|---|
| `pre-rewrite-20261204-1401` | `9958e24` | 今天 24 个测量提交之后、**在飞改动提交之前**的状态 |
| `pre-rewrite-20261204-1401-with-inflight` | `1fc3594` | **加上**最后一批在飞诊断（`VICTORY_VRAM` / `VICTORY_RESIDENT_BATCH` / `VICTORY_PIPE_FIRST` / `descriptor::host` 的 flush 点） |

两个标签都已推到 `ssh` 远端（`github.com/XiaMo233M/victory-compat-perf`）。

恢复方式：

```
git checkout pre-rewrite-20261204-1401-with-inflight   # 完整状态
git checkout main                                       # 回到最新
```

## 二、这个目录里的文件

- `in-flight.patch` —— 提交前那批在飞改动的原始补丁（44,235 B）。**已被 `1fc3594` 收进 HEAD**，留着只为看当时的原始形态。

## 三、为什么重写（实测依据）

| 事实 | 数 | 出处 |
|---|---|---|
| 主机（算力约 1/3.5）跑完整帧 | **33.3 ms** | 主机基线 |
| 本层在这张快 3.5 倍的卡上跑同一帧 | **87.6 ms** | `gpu-why.md` §6.9 |
| ⇒ 层本身效率 | **约主机的 1/9** | 相除 |
| 翻译膨胀 | **2.50×**（40.56M → 101.54M 指令） | `translation-bloat.md` §3 |
| 其中浮点语义仿真 | **45.5%**（legacy_mul 34.5% + max/min/med3 7.2%） | `translation-bloat.md` §10 |
| 管线切换的卡上成本 | **0.104 µs**（真管线）、换 shader **0.10 µs** | `rewrite-feasibility.md` §4.1/§4.2 |
| 每 run 成本 | **37.7 µs**（切换只占 0.1 µs ⇒ 几乎全是「活」） | 同上 |
| 每 bind 的 view/状态路径 | **11–13 µs CPU**，与条目数无关（r²=0.07） | `descriptor-traffic.md` |
| 我方整份副本 | **10.7–12.2 GB**（纹理 6.05 GB / 41,989 份） | `state.md` t21 |

**单点优化的量级错配**：`legacy_mul` 卡上 −4.8%（≈−4 ms）、`MakeResident` −20% residency（≈−1 ms）。
**两者都兑现也只到 ~82 ms，离 16.7 ms 差 5 倍。**

## 四、重写要继承的资产（不要重走）

### 测量与诊断（24 个提交，全部是资产）

- **11 条否死结论**，每条带机制与数字：显存超订、换页、降频、列表边界（2.02 µs）、合并相邻 draw（0 ms，构造上不可能）、拷贝队列分离、culling 是主因、切换成本、翻译 5 倍（实为 2.50）、14 个程序丢正文（实为死代码）、整表镜像。
- **卡上时间前十名名单**（`gpu-why.md` §13）：shadowmask 14.32、头发 22.4、蒙皮 10.9、weathering 5.51、RT binning 5.15、bvh skinning 4.64… 合计 **69 ms（79%）**。
- **换算系数**：17.6% 指令 ≈ **4.8% 卡上**（≈ −0.88 µs/draw）。
- **三条 kernel 三种机制**（`gpu-why.md` §14）：shadowmask 吞吐受限的真活（重发比 0.94）；头发部分冷（0.83，≈1.9 ms/帧）；ped 蒙皮冷缓存（0.33，≈4 ms/帧）。

### 干净的尺子（离线、不受游戏内存病理污染）

- `crates/victory2-dev/examples/switch-cost.rs` —— 四臂微基准（`switch` / `same` / `rebind` / `vary`），**新层从第一天就该用它量切换与绘制**。

### 诊断开关（新层应自带同类能力）

`VICTORY_VRAM` / `VICTORY_MEM_LEDGER` / `VICTORY_DESC_TRAFFIC` / `VICTORY_PIPE_FIRST` / `VICTORY_REPEAT_PIPELINE` / `VICTORY_GPU_PIPES` / `VICTORY_DROP_REPORT`

**全部默认关**，打开后能在一跑里给出：显存两段组预算、我方内存分类账、每 bind 流量、run 内两段拆分、同帧重发对比、逐管线价格、被丢管线命名。

## 五、重写要推翻的

1. **翻译方式**：`victory-shader`（51,683 行）的 GFX10 ISA → DXIL 发射器。膨胀 2.50×，45.5% 是语义仿真。
2. **每 bind 的 view/状态路径**：4 次 `Create*View` + 4 次 `ensure_state` + 4 次 `twin_use` + 5 次 refresh 声明，全是固定开销。**新层必须一次创建、复用。**
3. **我方 10.7–12.2 GB 整份副本**：host 纹理副本 6.05 GB、标题内存副本 4.2 GB。新层要么不复制，要么按需。
4. **一帧 2,166 个列表**：边界只值 2.02 µs，但**每列表的首次 bind 是贵的**。新层应一帧一个列表。
5. **`victory-gpu` 108,288 行的整体组织**。

## 六、验收口径与一条防线

用户选定：**只比 fps 与 µs/draw**（不做逐像素一致性）。

**已知风险**：今天真实发生过「丢约 16% 工作换来的 fps」——
332 条 RT 管线在创建中、RT 构建器阶段被跳过（`a2945db`、`51d249a`）。

**建议的最低防线**（不改变用户选择）：
新层帧行必须报 `draws/帧` 与 `dropped` 计数，并与旧层同场景对比这两个数。
**同场景 draws 少一大截，就是少做了活，不是加速。**

## 七、其它备份

- `E:\vt\backup\cool_fox-src-20261127-1216.zip`（最早已知源码快照）
- `E:\vt\backup\cool_fox-src-M1-20261128-1508.zip`
- `E:\vt\stop-20261203-1503\`（12-03 收工快照）
- `E:\vt\stop-20261204-1148\`（今天 11:48 快照）
- `E:\vt\t*\`（每一条任务的原始日志、截图、脚本，按任务号分目录）
