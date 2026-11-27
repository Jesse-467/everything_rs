# RsIndex v1 后端实施方案

GUI 可以从本次交付开始联调。`rs-protocol` 已提供可编译的协议类型、双向帧编解码和请求校验。内存示例完成握手、搜索、跳到第 40,000 行、拉取两行和释放快照。MFT 扫描、持续 USN 消费、生产搜索引擎、磁盘缓存和 SCM 服务属于下述实施里程碑。

## 1. Cargo Workspace 目录架构

项目根目录为 `core`。五个 crate 共用该目录下的 `Cargo.toml` 和 `Cargo.lock`。

| 路径 | 职责与依赖边界 |
| --- | --- |
| `crates/protocol` · `rs-protocol` | 双方共享的 Rust 类型、字节格式、容量上限和错误码。依赖 `serde`、`postcard`，可以在任何平台构建。 |
| `crates/core` · `rs-index-core` | 紧凑索引、查询计划、名字和路径匹配、排序、快照与持久化格式。使用对象槽和目录项槽表达身份。当前交付包含可执行的布局、名字池和恢复判定。 |
| `crates/service` · `rs-service` | 唯一持有卷句柄和生产索引的进程。依赖 core 和 protocol，负责将协议翻译成内部查询，注入可见性视图。现有库定义启动决策、握手、生产管道 DACL 和按字节预算取页。M1 加入只读控制台入口，M4 加入 SCM 与管道服务器。 |
| `crates/sdk` · `rs-sdk` | 仅依赖 protocol。分配请求编号、收发帧，供 GUI 工作线程使用。M4 在此实现连接验证、读循环、请求分发和重连。GUI 主程序使用 `asInvoker`。 |
| `crates/cli` · `rs-cli` | 普通用户客户端，仅依赖 SDK。现有 `wire-example` 输出真实握手帧。M4 的通用搜索 CLI 与 GUI 走同一条管道。M1 的特权扫盘 CLI 放在 service 包内。 |

生产数据流为 `GUI / CLI → SDK → 本机命名管道 → service → core`。M1/M4 用微软 `windows` crate 封装 Win32。M2 的热路径用 `memchr`、`rayon` 和 `regex`，单写者的 FRN 表可用 `hashbrown::HashTable`，索引代用 `arc-swap` 发布。当前线上编码选用有稳定 v1 格式规范的 Postcard。原 `bincode` crate 已被 RustSec 标记为停止维护。[windows-rs](https://github.com/microsoft/windows-rs) · [Postcard 格式规范](https://postcard.jamesmunns.com/wire-format) · [RustSec 公告](https://rustsec.org/advisories/RUSTSEC-2025-0141)

扩展入口分三处。service 的数据源输出卷标识、全量目录项、带游标的变更批，后续目录监听器可以接入同一写入器。core 的查询执行器可以在文件名过滤后接入正文索引。HTTP 适配器通过单独的客户端身份认证和授权接入查询接口，部署时保持 Windows 服务只监听本地管道。

## 2. protocol 协议契约与 GUI 对接

GUI 依赖 SDK 后可通过 `rs_sdk::protocol` 引用完整 Rust 定义。客户端和服务端共用帧编解码，服务端可复用按字节预算取页的函数，GUI 可独立运行视口示例。[协议类型](crates/protocol/src/lib.rs) · [帧编解码](crates/protocol/src/wire.rs) · [服务端取页](crates/service/src/page.rs) · [GUI 视口示例](crates/sdk/examples/viewport.rs)

```text
Hello { min: 1, max: 1 }               → Welcome { version, max_page, ... }
Search { program, sort, duplicates, ... } → SearchReady { snapshot, generation, total, incomplete_volumes }
FetchPage { snapshot, offset, limit }   → Page { snapshot, offset, rows, next_offset }
Release { snapshot }                   → Ack
Cancel { target: request_id }          → Ack（目标请求以原编号独立结束）
Status                                 → Status { generation, volumes }
```

**分帧与版本。** 字节模式、全双工。16 字节帧头依次是 `RSIP` 四个 ASCII 字节、`u32 LE` 载荷字节数和 `u64 LE` 请求编号。请求编号从 1 递增，每条连接单独计数。方向决定载荷类型 `Request` 或 `Response`。双方先完成 `Hello/Welcome` 才发送业务请求。握手编码跨版本保留，区间无交集返回 `VERSION_MISMATCH` 后关闭。已发布版本冻结字段顺序、枚举变体顺序和含义。改变这些内容须协商新版本。

每帧请求最多 64 KiB，响应最多 1 MiB。先读定长头并校验，再分配载荷。`read_exact` 处理半包和粘包，解析后要求刚好耗尽载荷。集合在反序列化时检查数量，查询使用扁平指令序列。帧损坏或部分写入失败即关闭连接，可解析但语义无效的请求使用原编号返回 `Error(Fault)`。不同请求可乱序完成，同一连接只有一个写帧者。握手请求 1 的完整黄金向量如下，空格仅方便阅读。

```text
52 53 49 50  03 00 00 00  01 00 00 00 00 00 00 00  00 01 01
```

| 类型 | 客户端与服务端共同遵循的语义 |
| --- | --- |
| `Search`、`Op`、`Filter` | `volumes=[]` 表示当前用户可见的固定 NTFS 卷。`program=[]` 匹配全部。非空程序为后缀表达式，最多 128 条指令。文本、筛选各压入一项，`And/Or` 取两项，`Not` 取一项，最后栈内须剩一项。例如“报告或预算，且扩展名为 pdf”编码为 `报告 预算 Or Extension("pdf") And`。GUI 文本框的解析可在 SDK 完成，管道只传结构化查询。 |
| `TextField`、`MatchMode` | 目标为基名或完整展示路径。`Contains` 是子串，`Glob` 对整个字段匹配，`*` 表示零个以上 Unicode 标量，`?` 表示一个，两者均可匹配路径分隔符。反斜杠在 glob 中按字面解释。`Regex` 按 Rust `regex` 语法查找。单模式最多 4096 个 UTF-8 字节。 |
| `case_sensitive` | 默认 UI 选择忽略大小写。忽略时采用 Unicode simple case folding，保留原始规范化形式。此规则用于文本、扩展名和同名分组。正则的初始大小写来自查询，模式内显式标志按正则语法生效。条目的身份始终使用原始 UTF-16 名称。 |
| `HalfOpen<T>`、`Filter` | 大小取逻辑 EOF 字节，日期取 `LastWriteTime`，使用 UTC FILETIME 的 100 ns 单位。区间 `[start,end)` 两端各可省略。用户选择自然日时，GUI 将当地两个午夜分别换算成 UTC。扩展名取基名最后一段，不含点，`.env`、`a.` 和无点名称的扩展名为空。多个扩展名用 `Or`。目录大小、无法获取的字段为 `None`。未知值参与筛选采用三值逻辑，`NOT Unknown = Unknown`，最终只收录 True。 |
| `Sort`、`Duplicates` | 支持索引顺序、名称、路径、扩展名、大小、修改时间，各可升降序。文本按查询大小写规则转换后按 Unicode 标量序比较，缺失值两个方向都置末。主键相同按卷 GUID、完整 FRN、父 FRN、原始名称升序打破平局。索引顺序按该代的卷和槽位。查重作用于通过权限和查询的文件，按同名、同大小或两者分组，至少两个不同 `(卷,FRN)` 才成组。目录和未知大小分别从文件分组和大小分组排除，零字节文件正常参与。 |
| `SearchReady`、`FetchPage`、`Page` | 初次只返回快照标识、代号、准确可见命中数和覆盖不完整的卷。`total` 是已收录行数。初建尚无可用授权视图时返回 `INDEX_NOT_READY`。已有可用结果但某卷离线、正在补录或退化为轮询时列入 `incomplete_volumes`。每页申请 1–512 行，起点从零开始，越过末尾返回空页。响应接近 1 MiB 时返回能装下的前缀，客户端从 `next_offset` 继续。服务端用检查过的算术处理 `u64` 偏移，末页的 `next_offset=None`。 |
| `FileEntry`、`Highlight` | 一行对应一条硬链接目录项。对象身份是卷 GUID 和完整 64 位 FRN，链接身份再加父 FRN 和原始基名。`full_path` 保留完整 UTF-16 码元，`name_start` 指向基名，`attributes` 包含重解析点标志。高亮区间为 `[start_u16,end_u16)`，分别相对所指的 Name 或 FullPath，避开有效代理对内部。仅标记实际满足的正向文本条件，按字段和位置归并重叠段，最多取前 64 段。零宽命中不染色。 |
| `Status`、`VolumeStatus`、`Fault` | 只返回调用者可见的卷及其阶段、元数据完整度和诊断码。错误以稳定的 `u16` 代码分支，`message` 用于显示，`op_index` 定位错误查询，`retry_after_ms` 指示重试时机。SDK 收到未知错误码时显示通用错误。编号 1–14 的完整定义见协议源码。 |

**快照生命周期。** 128 位随机快照标识绑定当前已认证连接和访问令牌。默认空闲 30 秒到期，成功取页续期。每条连接最多保留两份，超配额先回收最旧的快照，断线全部释放。索引写入期间，读者引用旧代的行、名字块和排序，滚动时视口不会跳行。权限变化、挂载路径变化或内存预算回收时返回 `SNAPSHOT_EXPIRED`，GUI 重发原查询。跨连接使用快照与快照不存在返回相同结果。

**连续输入。** 新按键发新编号，GUI 可以发送 `Cancel` 并丢弃旧编号的迟到响应。每个成功解析的业务请求仅有一次终态响应。取消被执行时原请求返回 `CANCELLED`，已经完成时原终态有效。`Cancel` 和 `Release` 对本连接内已结束的目标幂等。GUI 将 `next_offset` 与 `snapshot` 一并校验，在业务工作线程收发，主线程只应用当前查询的视口数据。

在此工作区执行以下命令可重现离线联调。示例索引完全位于内存。Cargo 的常规构建会写入构建目录，严禁宿主机写入的场景按第 4 节在独立测试环境执行。

```powershell
cargo run --locked -p rs-cli -- wire-example
cargo run --locked -p rs-sdk --example viewport
cargo test --locked --workspace
```

## 3. 核心内存结构与索引引擎

### 名称、对象和目录项

每卷独立分配对象槽和目录项槽。下图的三个定长结构使用编译期断言验证内存大小，磁盘格式单独逐字段编码。[core 源码](crates/core/src/lib.rs)

```text
本卷完整 FRN ── 哈希表 ──► ObjectSlot
                           ObjectRow  32 B
                           frn:u64, size:u64, modified:i64, attrs:u32, primary_link:u32
                                  ▲                     │
                                  │ object              ▼
                       LinkRow  16 B ◄────────────── LinkSlot
                       object:u32, parent_object:u32, name:NameRef
                                      │                   │
                             父目录 ObjectSlot       NameRef  8 B
                                                        pos:u32, byte_len:u16, encoding:u16
                                                           │
                                                      64 KiB 名称块
```

- 一个 NTFS 对象占一条 ObjectRow。每个可枚举的长名称占一条 LinkRow。普通对象直接保存主链接，多硬链接对象另用稀疏表维护其他链接。目录只有一条用于拼接的主链接。对象、链接存活及元数据有效性用位图保存，`None` 与大小零可区分。FRN 保存全部 64 位，包括文件记录重用时用于区分代际的部分。
- 名字池在每卷内分块。纯 ASCII 每码元 1 字节，其他名称保留原始 UTF-16LE，每码元 2 字节。`pos` 高 16 位为块号，低 16 位为块内偏移，名字不跨块。改名时追加新名字，回收已无读者的块。持久化前可压实。展示和正则匹配时，将孤立代理项映射成一个 U+FFFD，同时保留原始数据供系统调用。Windows 客户端由原始码元构造 `OsString::from_wide`。[Rust 的 Windows 字符串接口](https://doc.rust-lang.org/std/os/windows/ffi/trait.OsStringExt.html)
- FRN 表按卷存 `ObjectSlot(u32)`，哈希来自对象行里的 FRN，碰撞时回读完整 FRN 比较。查询按槽扫描，哈希表由卷写入者独占。补录期间父目录可能尚未出现，用临时 `parent_frn → 待绑定链接` 表解析。卷根 FRN 取自真实根目录句柄。根用哨兵结束。未能连到已知根、循环或越界的路径暂缓发布并安排复核。
- 拼路径时从链接走父目录到卷根，再反向写入线程自己的缓冲区。基本名查询只在出页时拼路径。路径查询按父目录缓存前缀，复用有上限的临时缓冲。目录改名只替换目录的链接，后代在新代自然得到新路径。旧快照仍使用旧链接。重解析点收录自身，目录扫描跳过其目标。盘符和目录挂载点是卷的展示入口，同一卷 GUID 只索引一次。

### 并发、检索与预算

每卷一个写入者归并 USN 批次。对象行和链接行按页分配，例如每页 4096 行。写入者仅复制有修改的页，名字块追加后封存。单个发布者把各卷的一致版本组成 `Arc<IndexGeneration>` 并原子替换，代内含页表、挂载点、消费游标和授权视图代号。每次搜索固定一次代号，Rayon 读任务不持有写锁，写入者也不复制整张 FRN 表。

查询先用卷范围和用户可见位图裁剪候选，再执行布尔表达式。可先做廉价的大小、日期、扩展名判断，但须保持 `Or/Not` 和未知值语义。名字按块并行扫描，区分大小写的 ASCII 子串使用 `memchr::memmem`，忽略大小写的 ASCII 使用等价的折叠匹配，Unicode 路径按需解码。正则每次查询只编译一次，限制编译大小和内存，支持按块取消。全路径通配符和正则可复用目录前缀。高亮只为请求的页计算，匹配引擎返回的 UTF-8 字节区间映射回原始 UTF-16 码元。

索引顺序查询把各分片匹配结果写成位图和分段前缀计数，`offset` 通过计数定位。自定义顺序只保存排序后的槽号，每百万命中约 4 MB。跨卷通过本代的卷起始槽表将局部 LinkSlot 映射到单个 `u32` 序号，构建时检查相加溢出。查重可按分组键排序槽号，对连续相等键比较完整值并清点不同 FileId。命中数、分组和排序都以授权后的目录项为输入。容纳百万结果无需物化百万个路径。

**百万项预算。** 以下按十进制 MB 估算，基准为 100 万条链接、至多 100 万个对象，编码后平均基名 32 字节。位图、页空隙、哈希表实际桶容量和旧代都要计费。

| 项目 | 预算 MB | 计费依据 |
| --- | ---: | --- |
| 对象行、目录项行 | 48 | `32 × 100 万 + 16 × 100 万` |
| 名字池 | 34 | 32 MB 名称有效载荷，2 MB 块尾和余量 |
| FRN 哈希表 | 12 | 槽号 4 B 加控制字节，含扩容取整。单表 2,097,152 个桶约 10.5 MB |
| 位图、页表、目录和稀疏硬链接表 | 8 | 含受限的用户可见位图和目录缓存 |
| 命中快照、旧代脏页、排序与工作缓冲 | 20 | 全局按实际容量限额，多连接共享预算 |
| 分配器、线程、管道和其他服务开销 | 18 | 实机统计进程开销 |
| **合计** | **140** | 距 150,000,000 字节上限预留 10 MB |

长名称数据集须单独验收。100 万个互异的 255 码元非 ASCII 基名仅原文就可能占 510 MB。生产模式可将冷名字块留在受保护的 `.db`，以有上限的只读块缓存换入，同时对活跃快照和写时复制内存设总预算。接近上限先回收过期快照和可重建缓存，受影响的视口收到 `SNAPSHOT_EXPIRED`。RAM-only 调试模式耗尽预算返回 `RESOURCE_LIMIT`。重建和整理按卷、按块进行，计入峰值，避免旧整库与新整库同时驻留。

**50 ms 的验收口径。** 用 Windows x64 Release、记录 CPU/内存/卷数、固定 100 万条语料和查询序列。热索引、热授权视图下，用 SDK 从发送 `Search` 到收到带准确总数的 `SearchReady` 计时，含管道、授权、过滤和所选排序。常用基名子串、扩展名与数值组合以 P95 ≤ 50 ms 为目标，分别记录稀疏和数十万命中。另报从按键到首个 100 行视口、热页拉取、复杂正则、全路径排序、冷授权、USN 写入并发的 P50/P95/P99。采样进程 `Private Bytes` 和工作集并记录重建峰值。任意正则、冷磁盘与首次权限遍历的延迟取决于输入和 I/O，这些项目要发布各自实测值。

### MFT、USN 与可恢复的 .db

1. **发现固定卷。** 用 `FindFirstVolumeW/FindNextVolumeW` 枚举卷 GUID，`GetDriveTypeW` 筛选 `DRIVE_FIXED`，`GetVolumeInformationW` 确认为 NTFS。`GetVolumePathNamesForVolumeNameW` 收集盘符和目录挂载点，按用户可达性优先选择盘符，再选稳定的挂载路径。无可见挂载路径的卷不对该用户展示。卷身份由 GUID、根句柄取得的卷序列号、根 FRN 组成，盘符变化重新绑定展示路径。断开、锁定、访问失败按卷报告并重试。[微软的卷挂载路径接口](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getvolumepathnamesforvolumenamew)
2. **固定全量扫描起点。** `FSCTL_QUERY_USN_JOURNAL` 取得 `(J, B=NextUsn)`。随后执行 `FSCTL_ENUM_USN_DATA`，`MFT_ENUM_DATA_V0` 从 `StartFileReferenceNumber=0, LowUsn=0, HighUsn=i64::MAX` 开始。枚举缓冲前 8 字节是下一轮的 FRN 枚举位置，后面才是记录。到 `ERROR_HANDLE_EOF` 结束，错误或异常无进展单独处理。全范围枚举可看到在初始锚点之后更新过的现存对象。[MFT_ENUM_DATA_V0](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-mft_enum_data_v0)
3. **补全目录项、逻辑大小和日期。** MFT 枚举的记录提供 FRN、父 FRN、名称、属性。`USN_RECORD_V2` 没有文件大小，journal 的 `TimeStamp` 表示事件时间，MFT 枚举的此字段为零。按真实目录批量读取 `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`，补齐同卷所有长文件名硬链接，并取得 `EndOfFile` 和 `LastWriteTime`。跳过 `.`、`..` 和 DOS 短名称别名。多硬链接、数据变化或有歧义时用 `OpenFileById(FILE_READ_ATTRIBUTES)` 和 `FileStandardInfo/FileBasicInfo` 取对象级最新值。共享冲突、文件消失和暂不可读分别处理，空缺值安排复查。[微软的 USN 记录规范](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fscc/d2a2b53e-bf78-4ef3-90c7-21b918fab304) · [目录批量元数据](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_both_dir_info) · [NTFS 硬链接语义](https://learn.microsoft.com/en-us/windows/win32/fileio/hard-links-and-junctions)
4. **消除扫描窗口。** 枚举与补录之后重新查询日志，捕获目标水位 `T=NextUsn`。在同一 `J` 下从 `B` 读取到至少 `T`，将事件作用在暂存代后发布。`FSCTL_READ_USN_JOURNAL` 使用 `UsnJournalID=J`、`ReasonMask=0xffffffff`、`ReturnOnlyOnClose=0`。输出首 8 字节是下一次读取的 **USN**，必须原样保存。只有前缀且游标未变表示目前无新记录。追平后使用可取消的等待或受控轮询。扫描时已包含的新状态通过幂等重读合并，查询获得服务的一致索引代。[微软的日志读取参数](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-read_usn_journal_data_v0) · [遍历 USN 缓冲区](https://learn.microsoft.com/en-us/windows/win32/fileio/walking-a-buffer-of-change-journal-records)
5. **逐批归并。** 创建、删除按完整对象和具体链接处理。改名的 OLD/NEW 可能跨缓冲、交错或只收到一侧，记录新旧父目录及 FRN，重新枚举相关目录或对象链接后原子替换。`HARD_LINK_CHANGE` 用 `FindFirstFileNameW/FindNextFileNameW` 枚举该对象的链接，按名称与父目录核对当前对象身份，删除单个别名只移除那条边。数据、基本信息、CLOSE 按脏对象合并并刷新元数据。USN 原因位可以累积。目录移动或 `SECURITY_CHANGE` 对相关子树的授权缓存发出失效通知。回放是幂等的，已删重建的对象按完整 FRN 区分。只有该批必要的目录核对完成，或可重试的元数据项已随同代持久化，才推进提交游标。[枚举文件的全部硬链接](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-findfirstfilenamew)
6. **识别缺口。** 恢复条件为卷身份和 Journal ID 均一致，且 `max(FirstUsn, LowestValidUsn) ≤ next_to_read ≤ NextUsn`。检查位于冷启、基线发布前和追平过程中。日志绕回、替换、删除中断或 `ERROR_JOURNAL_ENTRY_DELETED` 使该卷进入重建。v1 在 NTFS 上支持 64 位 FRN 的 V2 记录，遇到其他主版本时保留游标并报告 `UNSUPPORTED_RECORD`。明确未启用日志的卷用只读目录基线加定时重扫，标注 `Polling/NO_JOURNAL`。持续不支持的记录版本也可进入轮询并标注原因。恢复可用后从新的日志锚点重建。[USN_JOURNAL_DATA_V0](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-usn_journal_data_v0)

**磁盘布局。** 每卷维护 A/B 两个快照文件，如 `<volume>.a.db` 与 `<volume>.b.db`。头部为固定小端字段，段落单独校验，可以顺序读取或按块恢复。

```text
Header    magic[8], db_version:u32, encoding_version:u32, generation:u64,
          volume_guid[16], volume_serial:u64, root_frn:u64,
          journal_id:u64, next_to_read:i64, section_count:u32, header_crc32:u32
Section   kind:u32, offset:u64, byte_len:u64, item_count:u64, section_crc32:u32
Payload   对象列、目录项、存活与有效位图、名称块目录与块、待重读的元数据项
```

头部校验覆盖头部和段目录，计算时将校验字段置零。加载时校验版本、数量上限、文件长度、偏移加法与乘法、段不重叠、CRC、字符串编码和边界、槽引用以及目录树可达性。哈希表从对象列重建。ACL 缓存只在内存中按令牌生成。轮询卷不恢复 USN 游标，重启后重新做只读基线。

检查点固定一个已发布的代，将其数据和该代 `next_to_read` 一起写到受保护目录内的同卷临时普通文件。逐段写入并 `sync_all`，关闭后用 `ReplaceFileW` 替换非活动槽，首次发布用同卷改名。上一份完整槽保留。启动时挑选经校验且可续读的最高代，失败再试前一份，必要时仅重建该卷。服务私有缓存目录从索引排除，缓存自身的写入不触发新的检查点。断电、空间不足或文件占用均不能让未落盘的数据提前推进游标。[微软的文件替换接口](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-replacefilew)

**unsafe 边界。** 当前交付的所有 crate 都启用了 `forbid(unsafe_code)`。M1/M4 将 service 和 SDK 的 crate 级设置改为 `deny(unsafe_code)`，仅在审计过的 Windows 适配模块局部允许必要 FFI。core 和 protocol 保持 `forbid`。卷句柄类型隐藏原始 HANDLE 和通用 IOCTL，所有句柄由 RAII 关闭。FFI 包装层持有缓冲区和 `OVERLAPPED` 直到完成，包括取消后取回完成通知。解析器接收已初始化的 `&[u8]`，仅使用系统报告的 `bytes_returned`。逐条校验公共头、版本、V2 固定字段下限、非零 RecordLength、记录边界、文件名偏移及偶数字节长度，所有偏移使用 checked 算术和小端读取。未知版本转入上述降级流程。禁止把任意缓冲区强转为结构体引用或假设名称以 NUL 结尾。只读数据库同样先校验再访问。[微软的可变长 USN 记录说明](https://learn.microsoft.com/en-us/windows/desktop/api/winioctl/ns-winioctl-usn_record_v2)

## 4. 权限拆分与安全开发规范

### SYSTEM 进程和本机命名管道

生产服务在会话 0 以 `LocalSystem` 运行。管道为 `\\.\pipe\RsIndex.v1`。服务端使用 `PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED` 与 `PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS`。首个实例额外使用 `FILE_FLAG_FIRST_PIPE_INSTANCE`，若名称已占用就终止该次启动。后续合法实例沿用相同 DACL，保留至少一个服务端实例直到停机。普通 GUI/CLI 连接管道，打开文件、拖放及 Shell 交互均由当前用户的 GUI 进程执行，保持与资源管理器相同的常规完整性级别。[CreateNamedPipeW](https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-createnamedpipew)

生产安全描述符已写入 [service 启动策略](crates/service/src/lib.rs)。

```text
O:SYG:SYD:P(A;;GA;;;SY)(A;;0x00120083;;;IU)
```

`O:SY` 指定 SYSTEM 所有者，`D:P` 保护显式 DACL。`SY` 有完全控制。`IU` 表示交互登录用户，允许的数据访问掩码为 `FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE`。SDK 调用 `CreateFileW` 时请求同一精确掩码。`READ_CONTROL` 用于验证所有者。普通用户缺少 `0x4`，该位在管道上代表 `FILE_CREATE_PIPE_INSTANCE`。Windows 的泛型写权限包含此位，所以客户端和 ACE 都使用明细权限。配合服务端拒绝远程客户端，覆盖本机普通桌面和交互式 RDP 会话。[微软的命名管道权限说明](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights) · [GetSecurityInfo](https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo)

SDK 使用 `SECURITY_SQOS_PRESENT | SECURITY_IMPERSONATION` 打开管道。在发送第一帧前，用同一管道句柄核对所有者为 SYSTEM，再将 `GetNamedPipeServerProcessId` 与 SCM 报告的、已进入 `RUNNING` 的本产品独立服务 PID 对照。不一致即关闭。服务侧在读取客户消息后使用 `ImpersonateNamedPipeClient` 取得实际客户端令牌，验证模拟级别并复制有效令牌。授权绑定连接、令牌标识、修改标识及登录会话，后续请求发现有效身份变化即失效重连。身份来源仅为操作系统。[模拟命名管道客户端](https://learn.microsoft.com/en-us/windows/win32/ipc/impersonating-a-named-pipe-client) · [取得服务端 PID](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeserverprocessid) · [查询 SCM 状态](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-queryservicestatusex)

**结果可见性。** SYSTEM 索引包含受保护路径。产品采用“用户能从选定挂载入口逐级枚举到该目录项”的披露规则。能凭已知路径直接打开、却不能列出祖先的条目，因此不会出现在这个用户的搜索中。

1. 每个有效令牌首次搜索时，专用授权线程在模拟身份下，从可访问挂载入口打开并枚举目录，要求 `FILE_LIST_DIRECTORY`。用实际枚举到的原始名称、父目录和完整文件 ID 构建可见链接位图。遇重解析点收录入口本身，跨卷通过独立的已授权挂载入口处理。逐个别名判权。只读元数据遵循用户能枚举到的目录信息。模拟失败按拒绝处理。线程结束模拟时使用 RAII `RevertToSelf`，恢复失败即终止服务进程。在模拟作用域内不跨越 await，也不把仅在线程上生效的身份假定为 Rayon 任务身份。[微软对目录列举与遍历权限的区分](https://learn.microsoft.com/en-us/windows-hardware/drivers/ifs/access-mask)
2. 搜索只处理 `索引候选 ∩ 当前令牌可见位图`，然后查重、排序并统计总数。卷状态同样按用户可见范围生成。ACL 更新、祖先移动、挂载变更、日志缺口或令牌变化使相应授权视图与快照失效。**发布总数前**追至本次查询采到的日志水位，核对授权视图属于相应的命名空间与权限代。权限核对尚未完成时等待重建或返回 `INDEX_NOT_READY`。轮询卷缺少可靠的失效日志，计算总数前须在用户令牌下重新核实可见目录。
3. 出页前核对权限代，并在调用者令牌下按当前路径复核本页涉及的目录链及条目身份，可在单页内合并重复目录检查。撤权、替换或有歧义时，使整份快照过期，GUI 清除缓存后重新搜索。文件系统授权以检查时刻为准，已经送达的内容无法撤回。共享计算资源时，结果快照和可见性缓存均按有效令牌隔离。

### 只读卷与本地调试

`ReadOnlyVolume` 只接受枚举器识别出的本机固定 NTFS 卷标识。设备句柄使用无尾反斜杠的 `\\?\Volume{GUID}` 或 `\\.\X:`，根目录句柄另用带尾反斜杠的根路径。用 `CreateFileW` 打开卷的参数固定如下。共享写、删允许其他进程正常操作卷，本服务取得的访问权只有读。[微软的卷句柄说明](https://learn.microsoft.com/en-us/windows/win32/fileio/obtaining-a-volume-handle-for-change-journal-operations) · [CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)

```text
dwDesiredAccess       = GENERIC_READ
dwShareMode           = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
dwCreationDisposition = OPEN_EXISTING
允许的卷控制操作       = FSCTL_QUERY_USN_JOURNAL / FSCTL_ENUM_USN_DATA / FSCTL_READ_USN_JOURNAL
```

卷封装只公开查询、枚举、续读三个方法。禁止用于卷的 `WriteFile`、创建或删除日志、锁卷、卸载卷、格式化和任意 IOCTL 转发。目录和元数据查询仅使用所需的列目录或读属性权限。持久化模块只接收服务私有目录下的普通缓存文件。客户端没有提供卷名、设备路径或缓存目标路径给 SYSTEM 打开的 RPC。

| 环境 | 操作和允许的写入 |
| --- | --- |
| 日常 GUI、协议和解析器开发 | 普通权限，内存生成 FRN/USN 缓冲和目录树。读写 `Cursor<Vec<u8>>`，用重复、截断、错位和损坏记录做回放。宿主仅在明确指定的项目目录写源码和构建产物。 |
| 真实 Win32 集成 | 使用可还原的独立 Windows VM，禁用宿主目录共享、宿主磁盘直通和网络盘转发，仅授权来宾中的测试 NTFS 卷。一次性管理员控制台运行计划入口 `rs-service console --volume <测试卷GUID> --cache off`，由 Ctrl+C 取消 I/O 并关闭句柄。缓存和 SCM 相关测试只写来宾私有目录或来宾 SCM。 |
| 普通 GUI 对提权控制台 | 开发控制台使用独立随机管道名，DACL 只授予启动者的登录 SID 和管理端。显式开发连接用已知启动进程 PID、所有者和临时端点校验，无需生产服务注册。生产客户端只接受生产服务身份。 |
| 要求宿主物理磁盘绝对零写入 | 将构建、虚拟磁盘和实机测试放到独立测试机或远端可丢弃 VM。即使应用只读，宿主 Windows 也可能写分页文件、系统日志和虚拟磁盘。只读卷访问可以由代码强制，整台运行中 Windows 的物理写入由隔离环境保证。 |

### 安装与卸载

安装是单独的管理员操作。计划入口 `rs-service install` 把可执行文件放在受保护的 `%ProgramFiles%\RsIndex`，以带引号的绝对路径调用 `CreateServiceW`，服务类型用 `SERVICE_WIN32_OWN_PROCESS`，账户为 LocalSystem。缓存位于 `%ProgramData%\RsIndex\Index`，ACL 仅授予 SYSTEM 和管理员，创建或打开目录时验证归属并拒绝重解析点替换。普通用户只需 SCM 的查询状态权限。安装仅记录本次创建的产品路径和服务名，重复运行先核实同名服务的归属，失败回滚本次创建项。[CreateServiceW](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-createservicew)

计划入口 `rs-service uninstall` 先停止接受连接，取消日志等待，停止服务并等待 `STOPPED`，调用 `DeleteService`，关闭所有 SCM 与服务句柄，再确认服务已消失。卸载程序从安装目录以外执行最终清理，以便删除产品可执行文件、私有缓存、临时文件和产品空目录。只按安装清单清理经规范化且验证归属的目标，支持重复卸载和恢复待删除状态。索引读取期间从未创建的卷日志无须反向操作。GUI 与 SDK 始终由普通用户启动。[DeleteService 的延迟删除语义](https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nf-winsvc-deleteservice)

## 5. Milestone 1–4 与验收

| 阶段 | 具体实施清单 | 通过条件 |
| --- | --- | --- |
| **M1 · 纯只读扫盘 CLI** | 在 service 包加 `scan-ro` 控制台命令。先让同一解析器处理合成 MFT/USN 缓冲，再接入卷发现、只读句柄和 MFT 枚举。调试版默认内存源，真实扫描须指定来宾测试卷。 | 核对每个打开卷的访问位、共享位和控制码。与来宾中预制的目录清单比对 FRN、父 FRN 和名称。验证多卷、仅目录挂载、拒绝访问、无日志、未知记录版本、损坏记录、取消和句柄释放。无服务注册、卷写入及缓存写入。 |
| **M2 · 内存索引与搜索** | 接入对象/链接表、元数据补录、Unicode 匹配、布尔查询、筛选、查重、稳定排序、版本化快照和可见性接口。GUI 使用相同协议在内存中先完成虚拟列表。 | 用中文、emoji、孤立代理项、跨目录同名、硬链接、大小未知与零、日期边界对照朴素实现。滚动期间改名、删除、并发查询、非 BMP 高亮完整。用第 3 节的 100 万项语料测内存和内核延迟，保留各类查询的报告。 |
| **M3 · USN 与持久化** | 实现 `B → 枚举 → 追平 → 实时订阅`，接入 dirty 批处理、目录改名、ACL 失效、A/B 快照、版本校验、只读轮询降级与逐卷恢复。 | 在来宾构建期间制造变动、交错改名及硬链接增删，最终与独立目录枚举比对。重启验证游标等于日志尾、恰逢开头、已绕回、Journal ID 改变、卷替换。注入临时文件写到一半、替换失败、损坏段、旧版本、磁盘满，均可由旧槽续读或重建。 |
| **M4 · Service 与 IPC** | 接入 LocalSystem SCM、临时提权控制台、本机命名管道、双向身份核对、按令牌筛选、快照配额/取消、普通 SDK 与 CLI、安装和卸载。 | 两个标准账户和不同会话并行测试。受限目录的名称、路径、命中数及重复组均不泄露。测试撤销 ACL、跨连接取页、假端点拒绝、远程拒绝、短帧、断线、超时、拖放与服务重启。确认 GUI 搜索从不提示 UAC。跑 SDK 端到端 50 ms 与进程 150 MB 基准，保存数据和机器配置。卸载后核对服务、产品文件及缓存清单。 |

本次已验证五个 crate 均可构建，全工作区 13 项测试通过，全目标 Clippy 检查通过。协议测试包含握手、查询、取页和错误的固定字节样本，服务取页测试覆盖长路径触发的短页与偏移上溢边界。内存示例从 100,000 个合成结果中取回第 40,000 和 40,001 号偏移的两行。真实卷、权限、服务安装和百万项性能数字均须在相应里程碑验收。
