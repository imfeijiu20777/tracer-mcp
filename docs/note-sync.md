# 便签（Notes）同步逻辑说明

> 适用范围：`tracer-common`（协议与存储共用层）、`tracer-app`（客户端）、`tracer-mcp`（服务端）。
> 读完本文应能回答：本地改动怎么上服务器、服务器投递的笔记怎么下来、冲突谁赢、删除怎么传播。

---

## 1. 总览：三个角色与两条通道

```
┌──────────────┐   NOTE_ALPN (zline/note/1)    ┌──────────────┐
│  tracer-app  │ ◄════ 两阶段增量同步 ════►     │  tracer-mcp  │
│  (客户端)     │                               │  (服务端)     │
│  本地 SQLite  │   MESSAGE_ALPN (zline/message/1)│  服务端 SQLite│
│              │ ◄════ NoteNotice 投递通知 ════ │              │
└──────────────┘                               └──────────────┘
```

- **共用层 `tracer-common`**：两端同构的表结构（[simpledb.rs](../tracer-common/src/simpledb.rs)）、协议对象（[note_obj.rs](../tracer-common/src/note_obj.rs)）、帧化传输（[framed.rs](../tracer-common/src/framed.rs)）。
- **同步通道**：客户端按需发起的一次性 QUIC 连接（`NOTE_ALPN`），跑两阶段增量同步协议。
- **投递通道**：服务端 MCP 工具 `send_note` 写入服务端库后，经常驻的 `MESSAGE_ALPN` 连接推 `NoteNotice`，客户端收到后自动触发同步取回内容。

核心设计一句话：**本地 CRUD 只写本地库（离线可用），同步是唯一的双向搬运工；合并按元数据 LWW，内容只在差异时传输。**

---

## 2. 数据模型

### 2.1 ZNote（全量行）

| 字段 | 说明 |
| --- | --- |
| `id` | 自增主键，**同步时按 id 识别同一条笔记** |
| `owner` | 归属人（客户端注册的 name），所有查询/合并都按 owner 隔离 |
| `title` / `content` | 内容本体 |
| `hash` | `content_hash(title, content)`，覆盖 title+content，**元数据相等即语义相等**的判定依据 |
| `created_at` / `updated_at` | Unix 秒级时间戳 |
| `deleted` | 墓碑标记：`1` = 已删除，作为一行状态参与同步，不是真删行 |

### 2.2 NoteMeta（元数据，同步阶段一的传输单位）

`id + created_at + updated_at + hash + deleted`——足够做合并判定，不含内容。墓碑传播因此是**零内容**的。

### 2.3 关键不变式

- 同一 `(owner, id)` 下，`(updated_at, hash, created_at, deleted)` 四元组决定一切；
- `hash` 覆盖 title+content，所以「元数据相同 ⇒ 内容必然相同」，阶段一可以只传元数据；
- `upsert_notes` **保留传入的 created_at/updated_at**，绝不能写 `now()`，否则破坏 LWW 时间戳（[simpledb.rs](../tracer-common/src/simpledb.rs) 注释明确写了这一点）。

---

## 3. 本地 CRUD（客户端，离线可用）

入口是 Tauri 命令（[lib.rs](../tracer-app/src-tauri/src/lib.rs)），全部只操作本地 `tracer.db`：

| 命令 | 行为 |
| --- | --- |
| `add_note` | 插入，`hash=content_hash(...)`，时间戳=now |
| `update_note` | 更新 title/content，刷新 hash 与 `updated_at`，**同时置 `deleted=0` 复活墓碑** |
| `delete_note` | 墓碑：置 `deleted=1` 并刷新 `updated_at`（删除也要参与 LWW 竞争） |
| `list_notes` | 不含墓碑（UI 视图） |
| `sync_notes` | 唯一与服务器交互的命令，见下节 |

owner 取自本地已注册的 name（`set_name` 设置），未设置时笔记命令报 `name not set`。

---

## 4. 两阶段增量同步协议

触发方式有两种：前端手动点 Sync，或收到 `NoteNotice` 后前端自动触发（`doSync`）。
客户端入口 [service.rs](../tracer-app/src-tauri/src/service.rs) `sync_notes()`，服务端入口 [note.rs](../tracer-mcp/src/engine/note.rs) `NodeManage::accept`。

### 4.1 时序

```
客户端                                              服务端
  │  ① list_all_notes 取本地全量(含墓碑) → 映射 NoteMeta   │
  │                                                      │
  │ ── Req::Meta{metas, last=false} ──►                  │  累积进 session.metas
  │ ◄────────────── Ack ──────────────                   │  （lockstep：中间帧一发一收）
  │ ── Req::Meta{metas, last=true} ───►                  │  sync_phase1 合并出计划
  │ ◄── Give(服务器赢家全量行块) ×N ──                     │  连发，期间客户端只读不发
  │ ◄── Need{need_push, tombstones} ──                   │  阶段一收尾
  │                                                      │
  │  ② 从本地全量筛 need_push 的行                         │
  │ ── Req::Push{notes, last=false} ──►                  │  累积进 session.push
  │ ◄────────────── Ack ──────────────                   │
  │ ── Req::Push{notes, last=true} ───►                  │  upsert_notes 批量落库
  │ ◄────────────── Done ─────────────                   │
  │                                                      │
  │  ③ apply_sync_result(give, tombstones) 写本地库        │
  │  ④ list_notes_by_name 返回最新列表给前端刷新            │
```

### 4.2 阶段一：元数据先行，服务端出计划

客户端把**全量元数据**分块上传（分块预算 2MiB/帧，帧上限 4MiB；空元数据也发一个空结束帧触发合并）。服务端收齐后执行 [simpledb.rs](../tracer-common/src/simpledb.rs) `sync_phase1`：

1. 取服务端全量元数据，与客户端元数据 `merge_metas`（LWW 合并，按 id 取并集）；
2. 对每个合并结果分类：
   - 两端四元组一致 → **跳过，零传输**；
   - 赢家是墓碑 → 进 `tombstones`（并立即 `apply_tombstones` 落服务端库）；
   - 服务端赢家且活着 → 取全量行进 `give`；
   - 客户端赢家 → id 进 `need_push`；
3. 响应 = `Give` 分块连发 + `Need{need_push, tombstones}` 收尾。

### 4.3 阶段二：按需补内容

客户端按 `need_push` 的 id 从本地筛出全量行，分块 `Push` 上传；服务端收齐后 `upsert_notes` 批量落库，回 `Done`。没有差异时同样发空结束帧。

### 4.4 为什么中间帧一律 lockstep（一发一收 Ack）

底层是 QUIC 流（[framed.rs](../tracer-common/src/framed.rs)，长度前缀帧）。如果一方持续猛发而对方只顾发自己的数据不读，可能撞上**流控窗口耗尽形成死锁**。中间块强制 `Ack`、阶段一末尾 `Give` 连发期间客户端只读不发，都是为了避免双向同时大量写入。

---

## 5. 合并规则：LWW 全序

合并键（[simpledb.rs](../tracer-common/src/simpledb.rs) `meta_key`）：

```
(updated_at, hash, created_at, deleted)  —— 字典序，大者赢
```

| 比较位 | 作用 |
| --- | --- |
| `updated_at` | 主键：最后写入赢（Last-Writer-Wins） |
| `hash` | 同秒冲突时按内容哈希定胜负（hash 覆盖 title+content） |
| `created_at` | 再一级的确定性 tie-break |
| `deleted` | 最后的兜底位 |

四元组构成**全序**，保证 `merge_metas(a, b) == merge_metas(b, a)`（交换律），两端各自合并收敛到同一结果。`simpledb` 的测试 `test_merge_lww` 覆盖了「较新更新赢 / 较新删除赢 / 较新更新复活旧删除 / 同秒交换律」四种场景。

---

## 6. 删除与复活（墓碑机制）

- **删除不是删行**：`delete_note` 置 `deleted=1` 并刷新 `updated_at`，墓碑随同步传播；
- **零内容传播**：墓碑只以 `NoteMeta` 形式在阶段一流动，不带 title/content；
- **本地无行也插墓碑**：`apply_tombstones` 对本地不存在的 id 插入一条空内容墓碑行——对端删除了本地从未见过的笔记，删除状态仍要继续向后传播；
- **复活**：任何 `update_note` 会置 `deleted=0` 并刷新 `updated_at`，较新的更新在 LWW 中自然赢过较旧的删除。

---

## 7. 服务端投递路径（send_note → NoteNotice）

这是「AI 给用户递便签」的入口，与手动同步互补：

1. MCP 工具 `send_note(name, title, content)`（[mcp.rs](../tracer-mcp/src/mcp.rs)）要求**收件人在线**（`has_user`）；
2. [service.rs](../tracer-mcp/src/engine/service.rs) `create_note_for`：先写服务端库（`owner=收件人`），再经 `MESSAGE_ALPN` 常驻连接推 `Payload::NoteNotice{id, title}`；
3. **推送失败不回滚落库**——笔记已在服务端，客户端下次同步仍能取回；
4. 客户端收到 `NoteNotice` → 前端弹「New note」提示并**自动触发 `doSync()`**，走第 4 节的两阶段同步把内容拉下来。

`NoteNotice` 在线协议里是文本帧 `note_notice|id|title`（[payload.rs](../tracer-common/src/payload.rs)，标题含 `|` 时按段拼回，有 roundtrip 测试）。

---

## 8. 实现要点与坑（改代码前必读）

1. **id 即身份，且两端各自分配自增 id**：客户端和服务端独立建库，各自 `AUTOINCREMENT`。同 owner 下撞 id 的两条「不同笔记」会被协议当成同一条走 LWW，后写覆盖先写。`upsert_notes` 的 `WHERE notes.owner = excluded.owner` 只防跨 owner 覆盖，不解决同 owner 撞 id。当前能跑通是因为实际部署里写入入口单一（本地建 + 服务端投递各管各的 id 段碰巧不撞），**多入口并发建笔记时要重新评估这一点**。
2. **`hash` 用的是 `std::collections::hash_map::DefaultHasher`**：不保证跨 Rust 版本稳定，也不抗恶意碰撞。两端同 workspace 同版本编译没问题；若未来拆版本发布，要换成固定算法（如 xxhash）。
3. **`updated_at` 是秒级**：同秒多次写入靠 `hash` tie-break，测试已覆盖；但「同秒同内容的不同操作」不可区分。
4. **rusqlite `Connection` 是 `Send` 不是 `Sync`**：服务端在锁内**同步**构造完响应再释放锁、然后异步发送（[note.rs](../tracer-mcp/src/engine/note.rs) `handle_request` 的注释），db 引用不能跨 await，否则 `tokio::spawn` 的 future 不是 `Send`。
5. **分块预算 2MiB / 帧上限 4MiB**：单条笔记自身超 4MiB 不支持（note_obj 注释明确写了）。
6. **同步前置条件**：已连接（`init_server` 成功）且已 `set_name`；`sync_notes` 命令里两处 `ok_or` 就是报这个。
7. **旧库迁移**：`init_schema` 会对缺 `deleted` 列的旧表 `ALTER TABLE` 补列，存量行默认未删除——两端共用此逻辑保证表结构同构。

---

## 9. 测试覆盖（simpledb 内联测试）

| 测试 | 验证点 |
| --- | --- |
| `test_insert_and_get` | 基本增查 |
| `test_old_schema_migration` | 旧表补 `deleted` 列 |
| `test_tombstone_delete_and_revive` | 墓碑对 UI 不可见 / Sync 可见 / 更新复活 |
| `test_merge_lww` | LWW 四种竞争 + 交换律 |
| `test_no_transfer_when_equal` | 两端一致时零传输 |
| `test_sync_convergence` | 完整两阶段后两端收敛一致 |
| `test_tombstone_propagation_and_revive` | 删除传播 + 复活后重新补内容 |

改协议或合并逻辑后跑 `cargo test -p tracer-common` 即可回归。

---

## 10. 一页纸速查

- **想加字段**：改 `ZNote`/`NoteMeta` + `init_schema` 迁移 + `row_to_note`/`meta_key`/`content_hash`（若参与相等性）+ 两端测试。
- **想改合并策略**：只动 `meta_key` 与 `merge_metas`，但**必须保持全序**，否则两端不收敛。
- **同步没反应**：查 ① 是否已连接已注册 name ② `NoteNotice` 是否到达（MESSAGE_ALPN 连接状态）③ 服务端 `handle_request` 的 warn 日志。
- **两端数据不一致**：先怀疑 `upsert_notes` 是否被改成了写 `now()` 时间戳，或某处绕过了 `hash` 重算。
