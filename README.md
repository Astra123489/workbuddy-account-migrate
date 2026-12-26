# workbuddy-account-migrate

> WorkBuddy 切换账号后对话记录不见了？一键恢复。

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)
[![Platform: macOS | Windows | Linux](https://img.shields.io/badge/Platform-macOS%20%7C%20Windows%20%7C%20Linux-blue.svg)](https://github.com/xiaoliuzhuan666/workbuddy-account-migrate)
[![Python 3.8+](https://img.shields.io/badge/Python-3.8+-green.svg)](https://www.python.org/)
[![Version 1.6.3](https://img.shields.io/badge/Version-1.6.3-brightgreen.svg)](https://github.com/xiaoliuzhuan666/workbuddy-account-migrate)

**[English](#english) | [中文](#chinese)**

---

<h2 id="chinese">中文</h2>

### 你是不是遇到了这个问题？

WorkBuddy 切换账号 / 重新登录 / 换了腾讯云身份后，**之前的对话记录全没了**？长期记忆、MCP 连接器配置也看不到了？

**数据其实没丢**——它们还在磁盘上，只是 WorkBuddy 用 `user_id` 做了账号隔离，新账号的 UI 看不到旧账号的数据。

本工具一键把旧账号的数据合并到当前登录账号，**对话记录、记忆、连接器全部恢复可见**。

```
切换账号前：                       切换账号后：
┌──────────────────┐              ┌──────────────────┐
│  账号 A           │              │  账号 B           │
│  26 个对话 ✅     │    ──→      │  26 个对话 ❌     │ ← UI 看不到了
│  13KB 记忆 ✅     │              │  13KB 记忆 ❌     │ ← 文件还在磁盘上
│  17 个 MCP ✅     │              │  17 个 MCP ❌     │
└──────────────────┘              └──────────────────┘
                                         │
                                    运行迁移脚本
                                         │
                                         ▼
                                  ┌──────────────────┐
                                  │  账号 B           │
                                  │  26 个对话 ✅     │ ← 合并到当前账号
                                  │  13KB 记忆 ✅     │ ← 追加去重
                                  │  17 个 MCP ✅     │ ← 深度合并
                                  └──────────────────┘
```

### 功能特性

| 特性 | 说明 |
|:---|:---|
| ✅ 交互式向导 | 运行即用，列出所有账号，手动选择目标/源账号，无需知道 user_id |
| ✅ 跨平台路径适配 | v1.4：storage.json 路径自动适配 macOS / Windows / Linux |
| ✅ 国内版 / 国际版 | 交互式向导可选版本，或 `--intl` 参数指定国际版（`~/.workbuddy-ai`） |
| ✅ Session 对话记录迁移 | 修改 SQLite 数据库中的 `user_id` 字段，对话记录全部回归 |
| ✅ Groups（组）迁移 | 侧边栏 Groups 来自 `spaces` 表；迁移时同步改写 `spaces.user_id`，**同名组合并成一个组**（会话、自动化、目录绑定全部合并，忽略大小写与多余空白）；历史遗留可用 `--repair-groups` / `--merge-groups` 一键修复与合并 |
| ✅ Memory 长期记忆合并 | 追加式去重合并，不会丢失当前账号已有记忆 |
| ✅ Connector MCP 连接器合并 | JSON 深度合并，目标账号已有配置保留不动 |
| ✅ 自动备份 + 回滚 | 迁移前自动备份数据库、记忆、连接器，支持一键回滚 |
| ✅ WAL 安全处理 | 迁移前后执行 SQLite checkpoint，确保数据持久化 |
| ✅ 登录态权威识别 | v1.6.3：以 `account-snapshot.json` 的 `primary.uid`（客户端真实登录态，**左侧面板按它过滤**）为权威，`storage.json` 降为兜底；两来源不一致时强烈提示显式传 `--target` |
| ✅ 迁移结果验证 | v1.3：UPDATE 后验证源 user_id 归零，确认迁移成功 |
| ✅ 云端通道映射重置 | v1.6.3：清掉旧账号的 `edge-sync` 映射行，对话按新账号通道重新上传（回滚自动还原）；`--keep-cloud-mapping` 可关闭 |
| 🧰 强制重登辅助脚本 | `scripts/force-relogin.sh`：客户端反复自动登录到错账号时逼它弹登录界面（附带实测局限说明） |
| ✅ 零依赖 | 仅需 Python 3.8+，无第三方包 |
| 📊 用量仪表盘 | 新增 **📊 Usage Dashboard** 标签页：按今日 / 近 7 天 / 近 30 天 / 累计估算 Credits 消耗、Token 用量与节省金额，附年度热力图、按模型 / 按项目 / 按天明细、模型平均 token/s 与每 2 秒刷新的实时 token/s（来自最近 30 天客户端日志中最近一次完成的调用）；只读扫描本地对话记录与日志，全部英文界面 |

### 快速开始

```bash
git clone https://github.com/xiaoliuzhuan666/workbuddy-account-migrate.git
cd workbuddy-account-migrate

# 方式一：启动桌面图形界面 (GUI 推荐)
python gui.py
# 或 Windows 下直接双击运行 launch_gui.bat
# 或使用 CLI 参数启动:
# python scripts/migrate.py --gui

# 方式二：命令行交互式向导
python3 scripts/migrate.py
```

> 受限 shell / 沙箱环境里 `git clone` 可能报「目标路径已存在」，改用 tarball：
> ```bash
> mkdir -p workbuddy-account-migrate && cd workbuddy-account-migrate
> curl -sSL https://codeload.github.com/xiaoliuzhuan666/workbuddy-account-migrate/tar.gz/refs/heads/main \
>   | tar xz --strip-components=1
> ```

运行效果：

```
======================================================================
WorkBuddy 版本选择
======================================================================

  1. 国内版（数据目录 ~/.workbuddy）
  2. 国际版（数据目录 ~/.workbuddy-ai）

请选择 WorkBuddy 版本（输入序号，默认 1）:
```

选择版本后进入账号选择：

```
======================================================================
WorkBuddy 账号迁移向导
======================================================================

请选择迁移方向：先选【目标账号】（接收数据），再选【源账号】（被迁移）

  序号   user_id                                  Sessions     Memory   Connectors
  ------------------------------------------------------------------------
  1      abc12345-6789-...                              18     13.0KB  17mcp/6conn
  2      def67890-1234-...                               7      5.1KB  17mcp/4conn

请选择【目标账号】（接收数据的账号，输入序号）: 1
```

输入序号即可，全程不需要知道 user_id。

**其他模式：**

```bash
# 仅诊断 — 查看所有账号数据分布
python3 scripts/migrate.py --diagnose

# 指定源账号迁移（高级用户）
python3 scripts/migrate.py --source <USER_ID>

# 显式指定目标账号（不依赖当前登录态推断，v1.4 新增）
python3 scripts/migrate.py --source <USER_ID> --target <USER_ID>

# 国际版（数据目录 ~/.workbuddy-ai）
python3 scripts/migrate.py --intl
python3 scripts/migrate.py --intl --diagnose
python3 scripts/migrate.py --intl --source <USER_ID>

# 显式指定数据目录（优先级高于 --intl）
python3 scripts/migrate.py --dir ~/.workbuddy-ai

# 回滚到指定备份
python3 scripts/migrate.py --rollback <TAG>

# 修复历史迁移遗留：收编仍挂在旧账号下的 Groups，并合并同名组
python3 scripts/migrate.py --repair-groups --target <USER_ID>

# 只合并当前账号内同名的 Groups（会话全部保留在一个组里）
python3 scripts/migrate.py --merge-groups --target <USER_ID>

# 迁移完成后自动重启 WorkBuddy 客户端（macOS），会话列表立即刷新
python3 scripts/migrate.py --source <USER_ID> --yes --restart
```

> **国内版 vs 国际版**：唯一区别是数据目录不同——国内版使用 `~/.workbuddy/`，国际版使用 `~/.workbuddy-ai/`。其他命令和行为完全一致。
> **目录优先级**：`--dir` > `--intl` > 自动探测（`~/.workbuddy-ai` 存在且非空时判为国际版，否则国内版）。交互式向导还会让你确认一次版本。

### 迁移内容

| 数据类型 | 存储位置 | 隔离方式 | 是否迁移 | 迁移策略 |
|:---|:---|:---|:---:|:---|
| Session 对话记录 | `workbuddy.db` sessions 表 | `user_id` 字段 | ✅ | UPDATE user_id |
| Groups（侧边栏分组） | `workbuddy.db` spaces 表（`sessions.space_id` 指向它） | `user_id` 字段 | ✅ | 迁移 `spaces.user_id`；同名组（忽略大小写/多余空白）合并成一个组，会话/`automations.space_id`/`space_folders` 一并合并，重复的 spaces 行删除 |
| 长期记忆 Memory | `~/.workbuddy/memory/{uid}_memory.md` | 按文件名 | ✅ | 追加去重合并 |
| Connector 连接器配置 | `~/.workbuddy/connectors/{uid}/mcp.json` | 按子目录 | ✅ | JSON 深度合并 |
| **云端通道映射** | `edge-sync-mapping*.db` 的 `msg_channel` | 按 `convmsg:{uid}` 记账 | ✅ **v1.6.3 新增** | 删除旧账号的映射行，让 EdgeSync 按新账号通道重传（回滚时从备份还原） |
| todos / tasks | `todos/{sessionId}.json`、`tasks/{sessionId}/` | 无隔离（按 sessionId） | ❌ | 不用迁；面板看不到任务是客户端只读当前 session 内存导致的 |
| Skills 技能 | `~/.workbuddy/skills/` | 无隔离 | ❌ | 全局共享，无需迁移 |
| Automations 定时任务 | `workbuddy.db` automations 表 | 无 user_id | ❌ | 全局共享，无需迁移 |
| Settings / MCP / Plugins | 全局配置文件 | 无隔离 | ❌ | 全局共享，无需迁移 |
| inspiration | `~/.workbuddy/inspiration/{uid}/` | 按 uid 子目录 | ❌ | 需要时手动 `mv` 到目标 uid 目录 |
| security | `~/.workbuddy/security/{uid}/` | 按 uid 子目录 | ❌ | 安全检测模块的加密库，**不要动** |
| storage/user-\<uid\>* | `~/.workbuddy/storage/` | 按 uid 子目录 | ❌ | 客户端 UI 偏好等，未迁移 |

> **为什么要管「云端通道映射」**：本地 `user_id` 改对只是让**本机**看得到；对话在云端仍挂在旧账号的 `convmsg:{旧uid}` 通道下，EdgeSync 会认为"已同步过"而不重传 —— 结果换台设备登录新账号时看不到这些历史。v1.6.3 起迁移会自动清掉旧账号的映射行（删前整库备份），回滚时自动还原。

### 单对话跨版本迁移（v1.6.0）

上面是「整个账号」的迁移。如果你只想把**某一个对话**从国内版搬到国际版（或反过来），用另一个脚本：

```bash
python3 scripts/migrate_session.py                 # 交互式向导，一步到位
python3 scripts/migrate_session.py --list          # 先看看国内版有哪些对话
python3 scripts/migrate_session.py --from domestic --to intl --session-id <SESSION_ID>
```

**与整账号迁移的区别**

| | `migrate.py` | `migrate_session.py` |
|:---|:---|:---|
| 范围 | 整个账号（全部对话 + 记忆 + 连接器） | **一个对话** |
| 版本 | 同一版本内 | **支持国内 ⇄ 国际** |
| 默认语义 | 合并（源保留） | **移动（源删除）**，可 `--mode copy` |

> **`--mode copy` 的语义**：无论源对话属于哪个账号，copy 都会**保留源**，在目标账号下克隆出一份新对话。
> 此前跨账号 + copy 走的是改 `user_id`（归属转移），源账号会丢失该对话，与"保留源"矛盾，已修正。

**⚠️ 迁移前必须关闭两个版本的 WorkBuddy 窗口**，脚本会检测并拒绝执行。原因：数据还在 WAL 里没落盘、客户端内存缓存会覆盖你的写入。

**一个对话实际包含哪些东西**（少一样客户端就显示异常）：

| 数据 | 位置 | 说明 |
|:---|:---|:---|
| session 行 | `workbuddy.db` sessions 表 | 跨库插入，`user_id` 改写为目标版本账号 |
| 用量行 | `session_usage` 表 | token 统计 |
| 工作区登记 | `workspaces` 表 | 否则客户端找不到路径 |
| **对话正文** | `projects/{slug}/{id}.jsonl` | **不复制的话对话是空的** |
| 工具结果 | `projects/{slug}/{id}/tool-results/*.txt` | 大工具输出外溢目录，缺失会丢内容 |

**冲突处理**（目标已存在时询问，并展示差异帮你判断）：

```
⚠️  目标版本已存在【标题相同】但 ID 不同的对话
  原因：标题一致但 id 不同，很可能是同一段对话被迁移过一次，
       再次迁移会在客户端里出现两条看起来一样的对话。

  指标          目标现有（将被覆盖）        源（将写入）
  ─────────────────────────────────────────────────────────
  ★ 最后活动    09-10 08:26                09-10 15:02
  ★ 消息数      5 条（我 5 / AI 0）         26 条（我 3 / AI 23）
  ★ 对话大小    453 B · 5 行               605.6 KB · 140 行
    最后提问    老的提问内容                …
  ─────────────────────────────────────────────────────────
  → 源比目标新 6 小时 36 分钟，消息多 21 条，内容远超目标（约 1369 倍）
  → 建议：覆盖（源更新且更完整）

  请确认 [y] 覆盖 / [s] 不覆盖（跳过该对话） / [n] 不操作（取消）:
```

- **硬冲突**（ID 相同）：`覆盖` / `不操作`
- **软冲突**（标题相同、ID 不同）：`覆盖` / `不覆盖` / `不操作`
- 覆盖时始终以**源的 ID** 写入并删除目标那条旧记录，保证正文文件名与 ID 一致

**同版本复制**（`--from` 与 `--to` 相同）

同一版本内有两种语义，脚本会自动判断：

| 情况 | 行为 |
|:---|:---|
| 源对话属于**别的账号** | 只把 `user_id` 改到当前账号（归属转移） |
| 源对话**已属于当前账号** | 克隆出一条新对话：新的 session id，标题加「（副本）」 |

克隆会一并处理三件容易漏掉的事：正文文件按新 id 改名、正文内部每条消息的
`"sessionId"` 全部改写为新 id、工具结果目录 `tool-results/` 一起复制。
原对话保持不变，回滚只删副本、不动原对话。

**参数**

| 参数 | 说明 | 默认 |
|:---|:---|:---|
| `--from` / `--to` | 源/目标版本 `domestic`\|`intl` | `domestic` |
| `--session-id` | 对话 id（支持前缀） | - |
| `--mode` | `move`（迁移后删源）/ `copy`（保留源并克隆一份到目标账号） | **`move`** |
| `--on-conflict` | `ask`/`skip`/`overwrite`/`newer`（无终端询问时 `ask` 降级为 `skip`） | `ask` |
| `--dry-run` | 只打印计划不写盘 | 关 |
| `--force` | 跳过"客户端必须关闭"检测 | 关 |
| `--backups` / `--rollback TAG` | 查看备份 / 回滚 | - |

回滚精确到单条，不影响其他对话：`python3 scripts/migrate_session.py --rollback <TAG>`。

> ⚠️ **平台说明**：单对话迁移的**完整跨版本链路仅 Windows 实测通过**（Windows 11 + Python 3.13）。
> macOS 已部分验证（2026-09-21）：`--list` 在国内版真实数据 fixture 上工作正常（含中文名渲染、
> 大小统计），脚本本身是跨平台的（路径走 pathlib、进程检测 Windows 用 `tasklist`、其他平台用
> `ps`），但跨版本迁移全流程在 macOS / Linux 未经实测，欢迎提 Issue 反馈。

### 自动换号路由（v1.6.4）

免费模型（如 **DeepSeek-V4.1-Flash**，`credits: x0.00`）每天有额度上限。
额度用尽后手动换号、再把正在做的对话挪过去，很打断思路。**自动换号路由**把这两步连起来：

1. 后台按间隔检查当前账号的免费额度；
2. 用尽后，从 `saved_accounts/` 里挑一个仍有额度、且不在冷却期的账号；
3. **先关闭客户端，再把当前账号完整合并到目标账号**（会话、同名 Group 合并、Memory、Connector、云端通道映射，等同于 Full Account Merge，自动备份可回滚），然后写入目标凭据、重启 WorkBuddy；若完整合并失败则退回只移交当前对话；
4. 重启后目标账号里有旧账号的全部会话与分组，当前对话直接继续，无需再手动合并一次。

**GUI**：主窗口新增 **🤖 Auto Account Router** 标签页，可设置监控模型、检查间隔、
剩余阈值、是否移交对话 / 自动重启 / 演练模式，并查看所有账号的实时额度与日志。
关闭主窗口时会自动停止监控线程。

**CLI**：

```bash
# 只看额度（不切换）
python scripts/auto_router.py --status

# 检查一次，必要时切换
python scripts/auto_router.py --once

# 常驻监控（默认每 60 秒检查一次）
python scripts/auto_router.py --watch --interval 60

# 演练：只记录“将会切换到谁”，不真正改凭据
python scripts/auto_router.py --once --dry-run
```

**额度判定**：路由只认真实的 HTTP 429 额度错误（客户端日志
`logs/<日期>/*.log` 中该模型的 `"error_category":"quota"`），并与账号的
`storage/user-<uid>-*/scoped/*/model-rate-limit-cap` 按时间（真实 cap 在 429 后约 1 秒内写入，窗口 10 秒）与重置时刻匹配。
**单独存在 cap 文件不算用尽**：客户端在打开对话时也会重写该文件，因此刚切换的
账号会从移交过来的对话继承上一个账号的「已用尽」时间。不同账号在同一个限流窗口内
确实会共享相同的 `resetAt`，所以不再按重置时刻判归属；只有「在账号激活之后改写、
却匹配到激活之前的 429」的 cap 才判为继承并忽略。当前账号还会直接检查激活之后
是否出现过真实 429，新的 429 会覆盖旧的继承证据。若客户端以后写入 `remaining`
字段，会优先按其数值判断，并支持 `--margin N` 提前切换。切换默认只有 300 秒冷却，
没有每日次数上限（可选配置 `max_switches_per_day`；0 表示不限，启用时按本地自然日计数）。

**配置**：GUI 的“保存设置”或 CLI `--save` 会写入 `auto_router_config.json`
（已在 `.gitignore` 中，避免把个人偏好带进仓库）；运行状态见 `auto_router_state.json`，
日志在 `auto_router_logs/YYYY-MM-DD.log`。

**回滚**：每次移交都会写单对话备份。`python3 scripts/migrate_session.py --rollback <TAG> --yes`
会同时还原 `user_id`、会话的 `space_id`，并在安全时把 Group 归属还给原账号
（若目标账号已在该组里新建对话则保留现状）。

> 说明：换号会重启客户端，正在进行中的 AI 回合会被中断；路由保证的是
> **对话本身随账号切换并可在新账号继续**，不会自动重放被打断的那一次回答。

### 用量仪表盘

主窗口新增 **📊 Usage Dashboard** 标签页（界面文字全部为英文），只读扫描本地
`projects/**/*.jsonl` 对话记录（国际版 `~/.workbuddy-ai/projects` 与国内版
`~/.workbuddy/projects`），按 `messageId` 去重，展示：

- **今日 / 近 7 天 / 近 30 天 / 累计** 的近似 Credits 消耗、Token 用量、免费调用估值与节省金额；
- **GitHub 风格年度热力图**（可按 Credits 估值或 Token 切换，悬停查看当天明细）；
- **按模型**（带平均 token/s、首 token 延迟）、**按项目** 与 **最近 14 天** 的明细表；
- **Live Token Speed** 卡片：每 2 秒读取最新客户端日志尾部，显示最近一次本地完成调用的端到端 token/s、首 token 后 token/s、TTFT 与距今时间（30 秒内标为 Live，否则标为 Idle）；只是最近一次已完成调用的样本，不是逐 token 的流式计数。

已计费的调用直接使用记录中的 `credit`；免费调用（`credit = 0`）按同一批记录中
付费 DeepSeek Flash 调用的实测单价估算（未缓存输入 17.6617、缓存输入 0.375、
输出 69.8309 Credits / 1M Tokens），金额按 `117 Credits ~= $1` 折算。以上均为
**估算值**，仅供了解用量与节省幅度，不代表官方账单。重复/复制的对话只计一次；
点击 **Refresh Usage**（或 F5）重新扫描，结果缓存在本地应用数据目录
（`%LOCALAPPDATA%\WorkBuddyAccountRotate\usage_dashboard_cache.json`，按对话与最近 30 天日志文件的
大小/修改时间、单价与本地时区自动失效），不会修改任何对话、日志或数据库，也不会上传。
模型平均速度来自日志里的 `agent.model_call.completed` 事件（`output_tokens / duration_ms`，另计
TTFT 后速度与首 token 延迟）；按项目分组取对话记录的 `cwd`，缺失时回退到对话所在目录名。

### 工作原理

**Step 1：自动诊断** — 从数据库、Memory 文件、Connector 目录三个来源自动发现所有账号。当前登录账号的判定顺序（v1.6.3）：**① `{数据目录}/storage/skeleton/account-snapshot.json` 的 `primary.uid`** → ② `storage.json` 的 `genie.userId` → ③ DB 中 session 数最多的 user_id。三者与 daemon 日志里的面板 uid 会一起打印出来，不一致时明确告警。
> v1.4~v1.6.2 曾以 `storage.json` 为唯一权威，但国内版实测它与客户端真实登录态**可能长期是两个不同的 uid**，导致迁移方向每次判错、迁完左侧列表仍然空白（2026-09-22 实例：用户为此来回折腾 6 次）。**判定口径已改为「客户端登录态优先」**；也别用"最新 session"推断——旧账号切换前的最后一条 session 可能比当前账号更新。

**Step 2：安全备份** — 迁移前自动备份到 `~/.workbuddy/migrate_backups/{timestamp}_{uid}/`

**Step 3：执行迁移** — Session 用 `UPDATE user_id`，Memory 逐行去重追加，Connector JSON 深度合并

**Step 4：持久化 + 验证** — 迁移后执行 WAL checkpoint 确保数据落盘，验证源 user_id 归零确认迁移成功

**Step 5：重启提示** — 提示重启 WorkBuddy 客户端，UI 刷新缓存后数据可见

### 兼容性

| 平台 | 状态 |
|:---|:---|
| WorkBuddy 国内版 (macOS) | ✅ 已测试 |
| WorkBuddy 国内版 (Windows) | ✅ 已适配（v1.4，`%APPDATA%` 路径，欢迎实测反馈） |
| WorkBuddy 国内版 (Linux) | ✅ 已适配（v1.4，`XDG_CONFIG_HOME` 路径，欢迎实测反馈） |
| WorkBuddy 国际版 (Windows) | ✅ 已测试（v1.5，数据目录 `~/.workbuddy-ai/`，使用 `--intl` 参数） |
| WorkBuddy 国际版 (macOS / Linux) | ⚠️ 理论支持，未实测 |
| CodeBuddy CLI | ❌ 不适用（见下方说明） |

> **国内版 vs 国际版**：国内版数据目录为 `~/.workbuddy/`，国际版为 `~/.workbuddy-ai/`。迁移工具默认操作国内版，加 `--intl` 参数操作国际版。交互式向导会提示选择版本。

**为什么不支持 CodeBuddy CLI？** CodeBuddy CLI 的记忆按项目维度隔离（`~/.codebuddy/memories/{project-id}/`），对话记录按 `{sessionId}.jsonl` 独立文件存储，不依赖 `user_id` 过滤，**不存在账号切换后数据丢失的问题**。如果你是 CodeBuddy 用户遇到类似问题，欢迎提 Issue。

### 安全规则

1. **必须先备份** — 迁移前自动创建备份，不可跳过
2. **源 ≠ 目标** — 防止自我覆盖
3. **Memory 追加不覆盖** — 不会丢失当前账号已有记忆
4. **Connector 深度合并** — 保留目标账号已有配置
5. **迁移后重启** — WorkBuddy 客户端有内存缓存
6. **备份 7 天可清** — 手动删除即可

### 回滚

```bash
ls ~/.workbuddy/migrate_backups/          # 国内版（国际版在 ~/.workbuddy-ai/migrate_backups/）
python3 scripts/migrate.py --rollback 20260525170000_abc12345
```

### 竞品对比

| 项目 | 定位 | 同平台账号切换 | Session 迁移 | Memory 迁移 |
|:---|:---|:---:|:---:|:---:|
| **本项目** | 同平台账号切换数据合并 | ✅ | ✅ | ✅ |
| [ai-memory-sync](https://github.com/supercrzy/ai-memory-sync) | 跨设备记忆同步 | ❌ | ❌ | ✅ |
| [claw-migrate](https://github.com/citriac/claw-migrate) | 跨平台记忆迁移 | ❌ | ❌ | ✅ |
| [workbuddy-manager](https://github.com/starsss0416/workbuddy-manager) | 本地会话管理 | ❌ | ✅ 本地 | ❌ |

**本项目填补的空白**：跨平台迁移和跨设备同步都有人做了，但**同平台账号切换后的数据合并**是唯一没人覆盖的场景。

### FAQ

**Q: WorkBuddy 切换账号后对话记录 / 历史记录真的没丢吗？**

A: 没丢。数据文件全部还在磁盘上，只是 UI 按 `user_id` 过滤导致看不到。本工具把这些数据合并到当前账号下即可恢复可见。

**Q: 迁移后旧账号数据还在吗？**

A: Session 的 `user_id` 被改为新账号，所以在旧账号的 UI 下不可见了。Memory 和 Connector 的源文件仍然保留，可手动清理。

**Q: 迁移后对话都过来了，但左侧 Groups（组）不见了，组里显示 “No tasks yet”？**

A: 这是旧版本只迁移了 `sessions.user_id`、没有迁移 `spaces.user_id` 导致的：会话已经归到新账号，但组本身还挂在旧账号下，侧栏按组所属账号过滤时就看不到。当前版本会在合并时一起迁移 Groups，并把同名组合并成一个组；已经迁过的数据可用 `python3 scripts/migrate.py --repair-groups --target <当前uid>`（或 GUI 里的 **🧩 Repair & Merge Groups** 按钮）一次性收编并合并同名组，然后重启 WorkBuddy。只会收编「组内会话已经属于目标账号」的组，不会误动其他账号还没迁移的组。

**Q: 合并账号后两个账号里同名的组变成了两个组？**

A: 现在合并时会把同名的组合并成一个组（忽略大小写和多余空白）：两个组里的对话、自动化（`automations.space_id`）和目录绑定（`space_folders`）都会归到保留下来的那个组下，重复的组被删除；如果当前账号里已经存在同名的重复组，也会一并合并成一个。历史遗留的重复组可以用 `python3 scripts/migrate.py --merge-groups --target <当前uid>`（或 `--repair-groups`、GUI 的 **🧩 Repair & Merge Groups** / **Repair & Merge Groups** 按钮）合并，改动前会自动备份，可 `--rollback` 还原。合并结果需重启 WorkBuddy 后生效。

**Q: 支持双向迁移吗？**

A: 支持。从 B 迁到 A 后，可以登录 B 再执行 `--source <A的user_id>`，或者用 `--target` 直接指定目标账号、无需切换登录。Memory 按行去重、Connector 按 key 合并，反向迁移不会产生重复内容。注意：反向迁移会把 A 名下**所有** session 一起迁走（包括 A 原有的）；如果只是想撤销上一次迁移，用 `--rollback` 回滚更干净。

**Q: 支持 CodeBuddy CLI 吗？**

A: 暂不支持。CodeBuddy CLI 不存在账号切换数据丢失的问题。详见上方「兼容性」章节。

**Q: Windows / Linux 可以用吗？**

A: 可以。v1.4 起 storage.json 路径已按平台自动适配（macOS `~/Library/Application Support/...`、Windows `%APPDATA%`、Linux `XDG_CONFIG_HOME`）。

**Q: 在 WorkBuddy / AI 助手的会话里运行脚本报错 `PermissionError: [Errno 13]` / mkdir 异常？**

A: 部分 AI 助手的会话内 Shell 会通过 `PYTHONPATH` 注入沙箱 shim（如 sitecustomize.py），劫持所有 Python 进程的文件操作——备份目录已存在时 `mkdir(exist_ok=True)` 也会抛异常，迁移还没开始就崩（2026-09-20 实战踩坑，SKILL.md 有记录）。解法是剥掉该变量运行（脚本仅用标准库，不需要它）：

```bash
env -u PYTHONPATH python3 scripts/migrate.py
```

### 项目结构

```
workbuddy-account-migrate/
├── README.md                              # 本文档
├── LICENSE                                # MIT 许可证
├── .gitignore                             # 排除敏感文件
├── SKILL.md                               # WorkBuddy Skill 描述符
├── scripts/
│   ├── migrate.py                         # 整账号迁移（同版本内）
│   └── migrate_session.py                 # 单对话迁移（支持跨版本，v1.6）
├── tests/
│   ├── prepare_fixture.py                 # 构造临时测试 fixture（只读复制真实数据）
│   └── run_tests.py                       # 端到端测试（86 项，含 migrate.py 单元级用例）
└── references/
    └── data_isolation_map.md              # 数据隔离全景图
```

> 测试全部在临时 fixture 中运行，不会触碰真实数据目录。
> `python3 tests/run_tests.py` 即可复现全部验证。
>
> ⚠️ **完整跨版本测试链仅 Windows 实测通过**（Windows 11 + Python 3.13）。fixture 复制的是本机
> 真实 WorkBuddy 数据，跨版本测试用例要求本机**同时有国内版和国际版**数据（fixture 缺某版目录
> 时会如实跳过并报告）。macOS 实测：仅有国内版数据时 fixture 只能造出 domestic 一半，
> `run_tests.py` 会因缺少国际版库中止——这是环境限制而非脚本缺陷。

### 贡献

- Bug 报告 / 功能请求 → [Issues](https://github.com/xiaoliuzhuan666/workbuddy-account-migrate/issues)
- 代码贡献 → 提交 PR，请确保无硬编码的 user_id 或 Token
- Windows / Linux 实测反馈 → 欢迎 Issue

### 已知限制

| 限制 | 说明 |
|:---|:---|
| Memory 多语义块 | 结构化 Memory 迁移是**追加**一个 `RAW_JSON` 块。WorkBuddy 客户端是否合并读取多个块未经验证——若客户端只读首块，迁移过去的记忆在文件里存在但 UI 不显示。脚本追加后会提示你去客户端确认 |
| 非 Windows 进程检测 | 客户端"必须关闭"检测在 Windows 用 `tasklist` 实测有效；macOS / Linux 走 `ps`，Electron 应用的进程名可能是包名，存在漏报，必要时用 `--force` 并自行确认 |
| 会话 `cwd` 为空 | 极少数会话记录里 `cwd` 为空，正文目录只能靠源侧目录名回退；若连这也取不到，脚本会中止而不是静默放错位置 |
| 正文 id 改写范围 | 只改写 `"sessionId":"..."` 字段值。消息正文里引用到的旧 id（日志、路径）保持原样——那是用户可见内容，不应被改 |

### 更新日志

#### v1.6.4 (2026-12-11)

**新增：自动换号路由（Auto Account Router）**

- 监控免费模型（默认 `deepseek-v4.1-flash`，`credits: x0.00`）的每日额度，用尽后自动切换到还有额度的已保存账号
- 切换前用 `handoff_session()` 把正在进行的对话（必要时连同独占 Group）移到目标账号，并写单对话备份，重启后可在新账号继续
- 排除 DeepSeek-SG 等付费路由；`model-rate-limit-cap` 同时支持“按账号嵌套”和“按 scope 扁平”两种存储布局，未来出现 `remaining` 时优先按数值判断
- 冷却时间、每日切换上限、演练模式（`--dry-run`）
- GUI 新增 **🤖 Auto Account Router** 标签页；CLI 新增 `scripts/auto_router.py --status/--once/--watch`
- 新增 `tests/test_auto_router.py`（模型归一化、额度解析、候选排序、handoff 分组语义）

#### v1.6.3 (2026-09-22)

**修复：目标账号会判成"另一个账号"，迁移"成功"但左侧列表依旧空白**

- **判定口径翻转**：`get_current_user_id()` 改为 **`account-snapshot.json` → `primary.uid` 优先**，`storage.json` 的 `genie.userId` 降为第二优先级、DB 会话数兜底。原因见下
- **踩到的坑**：国内版 `storage.json` 记的账号（扩展侧）与客户端真实登录态可以是两个不同 uid，且**长期不一致**。工具当时按 `storage.json` 选目标，每次都把数据并到「面板看不到」的那个账号，用户重启后依然是空列表，来回试了 6 次
- **diagnose 重排**：并列打印四个信号 —— 客户端登录态(account-snapshot) / 扩展侧记录(storage.json) / daemon 最近一次 `listSessions` 的 uid / DB 各账号会话数；不一致时直接给出「迁移务必带 `--target`」的结论
- **migrate 新增 Phase 4.5 一致性检查**：目标账号 ≠ 客户端登录态时，明确列出两条补救路径（切账号看 / 回滚后加 `--target` 重跑），不再只提示"迁移完成"
- **迁移前告警**：打印目标账号时同时打印客户端登录态，`--target` 与登录态不符会先警告（`--target` 是手动指定时提示"确认有意为之"）
- **备份 meta 补字段**：`meta.json` 除 `target_uid` 外新增 `source_uid`、`client_login_uid`、`storage_json_uid`、`session_counts` —— 事后复盘"当时到底登在哪个账号"全靠它
- **建议命令带 `--target`**：`--diagnose` 的迁移建议按数据量排序，并直接输出含 `--target` 的完整命令（0 数据的账号不再生成命令）
- **修 daemon 日志解析**：嵌套 JSON 的引号是转义的（`\"userId\":\"...\"`），原正则匹配不到面板 uid

**（沿用 v1.6.2）沙箱 shim 与 `--restart`**：脚本启动自动剥离 `PYTHONPATH`；`--restart` 迁移后自动重启客户端。

**新增：云端通道映射重置（`edge-sync-mapping*.db`）**

- 本地 `user_id` 改对只让**本机**看得到；对话在云端仍挂在 `convmsg:{旧uid}` 通道下，EdgeSync 认为"已同步过"不会重传 → **换台设备登录新账号看不到这些历史**
- 迁移时自动删除旧账号的映射行（只删映射、不碰对话内容，删前整库备份到 `<备份>/edge-sync/`），下次启动客户端由 EdgeSync 重新上传
- `--rollback` 会一并还原映射库；`--keep-cloud-mapping` 可跳过本步骤

**新增：`scripts/force-relogin.sh`（强制重登辅助）**

- 客户端反复自动登录到错账号时，移走 `storage/skeleton/account-snapshot.json` 逼它弹登录；`--restore` 还原，默认检测客户端是否已退出
- 脚本头部如实写明实测局限：**能拿到正确账号，但挡不住约 1 分钟后的自动回切**（回切源头在加密凭据层），因此长期方案是把数据并到客户端实际登录的账号

**交互向导标记目标账号**

- 账号列表给「客户端登录态」那一行加 `← 客户端登录态（面板按它过滤）` 标记，并提示**目标通常就选它**，避免人工选错方向
- 迁移前打印目标账号时同时打印客户端登录态；两者不符先告警

**测试与文档**

- `tests/run_tests.py`：本机缺国际版数据时显式跳过（退出码 0），不再抛 `sqlite3 "unable to open database file"` traceback
- README/SKILL 补「迁移边界」清单（todos / inspiration / security / storage/user-* 为何不迁）、「登录态有两个来源」章节、tarball 安装方式

#### v1.6.0 (2026-09-10)

**新增：`scripts/migrate_session.py` — 单对话跨版本迁移**（本节主体来自 [@bukall](https://github.com/bukall)，PR #5）

只迁移**指定的一个对话**，并支持**国内版 ⇄ 国际版**双向：

- 默认 `move`（迁移后删除源版本中的该对话），可选 `--mode copy` 保留源
- 迁移单元完整：**session 行 + `session_usage` + `workspaces` 登记 + `projects/*.jsonl` 对话正文**。只搬数据库行是不够的，正文不在数据库里，漏了对话就是空的
- 跨版本迁移自动把 `user_id` 改写为目标版本当前登录账号，否则目标版本里依然看不到
- 冲突分级询问：
  - 硬冲突（ID 相同）→ 覆盖 / 不操作
  - 软冲突（标题相同、ID 不同，多为重复迁移）→ 覆盖 / 不覆盖 / 不操作
  - 询问时展示差异对比（最后活动时间、消息数、对话大小、工具调用、token 用量、最后提问）并给出覆盖建议
- 覆盖时始终以**源的 ID** 写入并删除目标那条旧记录，保证正文文件名与 ID 一致
- 备份精确到单条，回滚不影响其他对话；`--dry-run` 可先预览
- 安全：迁移前检测客户端是否运行，**未关闭则拒绝执行**（WAL 未落盘 + 内存缓存会覆盖写入）
- 新增 `tests/`：`prepare_fixture.py` 从真实数据只读复制出临时 fixture，`run_tests.py` 提供 86 项端到端 + 单元级测试，全程在临时目录运行

**修复：正文含 `tool-results/` 目录时备份直接崩溃**

- 大工具输出会被外溢到 `projects/{slug}/{id}/tool-results/*.txt`（一个与会话同名的**目录**）。
  备份阶段对目录调用 `shutil.copy2()` 在 Windows 上抛 `PermissionError: [Errno 13]`，
  整个迁移中断。现在文件与目录统一走 `copy_path()` / `remove_path()`
- 同一根因还波及迁移复制、move 删源、回滚还原、软冲突清理旧记录四处，一并修复
- 对话大小统计改为递归累加，此前 `tool-results/` 被算成 0，显示的体积偏小
- 列表里区分显示「N 个文件 + N 个目录（tool-results）」，不再让人误以为多出异常项

**修复：同版本选 copy 时提示「无需迁移」却什么也没做**

- `_migrate_intra` 原先只实现「改 `user_id`」一种语义，源对话已属于当前账号时无从可改就空转
- 现在自动按**克隆**处理：生成新 session id，标题加「（副本）」，复制正文与任务数据
- 克隆会改写正文中每条消息的 `"sessionId"`（否则副本内部仍指向原对话）、
  并按新 id 重命名正文文件与 `tool-results/` 目录
- 回滚按 `kind=session_clone` 单独处理，**只删副本、不动原对话**
  （走通用回滚分支会按原 id 删行，把原始对话一起删掉）
- 备份中途失败会自清理，不再残留没有 `meta.json` 的半成品目录

**改进：原有 `scripts/migrate.py`**

- 当前账号识别：国内版继续以平台 `storage.json` 的 `genie.userId` 为权威；国际版使用数据目录内的 `storage/skeleton/account-snapshot.json` → `primary.uid`（跨平台路径统一，不依赖 `%APPDATA%` 探测，来自 [@fhjowe](https://github.com/fhjowe)，PR #6）；两者都取不到时回落 DB 中 session 数最多的 `user_id`
- 回滚安全性：备份 `meta.json` 缺失导致 `target_uid` 为空时，跳过 Memory / Connectors 恢复。原先路径会退化成整个 `connectors/` 目录并被 `rmtree` **删光所有账号的连接器配置**
- 回滚完整性：Connectors / Memory 的恢复不再要求目标当前必须存在，只要备份里有就恢复。原先迁移后清理过目录就恢复不了
- Memory 迁移在 `memory/` 目录不存在时自动创建，不再报错

#### v1.6.2 (2026-09-22)

**修复：WorkBuddy 会话内运行被沙箱 shim 劫持导致迁移崩溃**

- WorkBuddy 会话的 Bash 里运行时，注入的 `PYTHONPATH` 指向沙箱 shim（sitecustomize.py）会劫持 `Path.mkdir`：即使传 `exist_ok=True`，目录已存在也抛 `PermissionError EEXIST`，迁移在备份阶段就崩溃（托管 Python 和系统 Python 都中招）
- 现在脚本启动时自动剥离 `PYTHONPATH` 并 re-exec 自身（等价于 `env -u PYTHONPATH python3 migrate.py ...`，但无需记住特殊用法）；所有 `mkdir` 处保留 `exists()` 先判断作为双保险

**新增：`--restart` 迁移完成后自动重启客户端**

- `python3 migrate.py --source <UID> --yes --restart`：迁移/回滚完成后延迟数秒自动退出并重新拉起 WorkBuddy（macOS），左侧会话列表立即刷新，不用手动重启
- 采用后台延迟执行（脱离进程组），脚本先输出完整结果再触发重启；在 WorkBuddy 会话内调用时当前 AI 会话会中断，属预期行为。Windows / Linux 提示手动重启

#### v1.6.1 (2026-09-21)

**修复：`migrate_session.py` 行为与文档不符 / 静默失败**（全部改动来自 [@bukall](https://github.com/bukall)，PR #5）

- `--mode copy` 跨账号时不再退化成"改 `user_id` 转移归属"：copy 一律保留源，克隆一份归属到目标账号
- 会话 `cwd` 为空时不再把正文静默写到 `projects/` 根目录（客户端按 `projects/<slug>/<id>.jsonl` 找，
  放根目录等于迁移成功却打不开）。现在按「行 cwd → 会话画像 cwd → 源正文所在目录名」三级回退，
  仍无法确定则中止并提示回滚
- 列表大小统计改为递归累加（`--list` 这一处漏改，`tool-results/` 仍被算成 ~4KB）
- 顶层补上 `sqlite3.Error` 分支：跨库插入撞上目标库新增的 NOT NULL 无默认值列时，
  给出"用 --rollback 回滚"的可操作提示，而不是 traceback
- 软冲突覆盖：被删掉的那条目标对话的 `session_usage` 现在会一起备份与回滚
- 客户端进程检测失败不再静默当成"已关闭"（要求显式 `--force`）；非 Windows 额外用
  `ps -eo args=` 匹配完整命令行，避免 Electron 包名漏报
- 正文 id 改写只动 `"sessionId":"..."` 字段值：以前整行 replace 会把消息正文里
  恰好出现同串 id 的文本（日志、路径）一起改坏

**修复：`migrate.py` 的数据安全与解析问题**

- 备份数据库改用 sqlite backup API（带 WAL），不再 `shutil.copy2` 主库文件
  ——客户端没退出时后者拿到的是陈旧快照；失败时退回文件复制并明确告警
- `PRAGMA wal_checkpoint` 的 busy 标志现在会判断：checkpoint 没做完时不再宣称"验证通过"
- Memory 结构化迁移改为与目标里**所有**已有 `memoryBlock` 比对，重复执行不再重复追加同一块
- `_get_storage_json_path()` 改为受 `WORKBUDDY_MIGRATE_HOME` / `--dir` 约束，
  不再去读真实机器的平台 storage.json；`STORAGE_JSON` 为 `None` 时不再直接 `open()`
- `get_connector_info()` 显式按 utf-8 读取 `mcp.json`（中文配置此前被静默吞掉显示 0 个 server）
- user_id 判定改用 UUID 形态匹配，不再"目录名含连字符就算账号"
- `--rollback` 支持 `--yes` 跳过确认；与 `--source` 等参数同时给出时明确报错，不再静默优先

#### v1.5.0 (2026-09-09)

**国内版 / 国际版双版本支持**

- **新增**：支持 WorkBuddy 国际版（数据目录 `~/.workbuddy-ai/`），通过 `--intl` 参数或交互式向导选择
- **改进**：交互式向导新增版本选择步骤，展示两个版本的路径区别
- **默认行为**：不加参数时自动探测数据目录（`~/.workbuddy-ai` 存在且非空判为国际版，否则国内版），`--intl` / `--dir` 可显式指定

#### v1.4.0 (2026-08-06)

**跨平台支持 + 当前账号识别修复**（感谢 [@yuren238](https://github.com/yuren238)，PR #1）

- **跨平台**：storage.json 路径自动适配 macOS / Windows / Linux，不再硬编码 macOS 路径
- **Bug 修复**：当前账号识别改为以 storage.json 为权威来源，DB 按 session 数最多做辅助验证。此前用"最新 session"推断，旧账号的最后一条 session 可能比当前账号更新，导致误把旧账号当成当前账号
- **新增**：`--target` 参数，可手动指定目标账号，无需切换登录
- **改进**：交互式向导改为手动选择目标/源账号，避免自动推断错误
- **Bug 修复**：Windows GBK 编码终端下 emoji 输出导致 UnicodeEncodeError 崩溃

#### v1.3.0 (2026-05-26)

**关键修复：账号切换后 storage.json 中 genie.userId 未同步，导致迁移被静默跳过**

- **Bug 修复**：`get_current_user_id()` 改为多源交叉验证——同时从 DB 最新 session 和 storage.json 读取 user_id，不一致时警告并优先使用 DB 值。此前仅依赖 `genie.userId`，账号切换后可能过时，导致 source=target 迁移被跳过。
- **Bug 修复**：`migrate_sessions()` 迁移后增加 WAL checkpoint + 验证源 user_id 归零。此前修改可能因 WAL 未落盘而在客户端重启后丢失。
- **文档更新**：SKILL.md 新增 AI 手动迁移最佳实践、3 条新踩坑记录。

#### v1.2.0 (2026-05-25)

- 新增历史任务恢复（`--list-tasks`、`--restore-tasks`）
- 新增交互式向导模式
- 新增 `--generate-commands` 生成 TaskCreate 命令

#### v1.1.0 (2026-05-25)

- 首次公开发布
- Session、Memory、Connector 迁移
- 自动备份 + 回滚

### License

[MIT](LICENSE) © 2026

---

<h2 id="english">English</h2>

### The Problem

After switching accounts in WorkBuddy (Tencent Cloud AI assistant desktop app), **all your previous conversation history, long-term memory, and MCP connector configs disappear from the UI**. The data is still on disk — just hidden by `user_id` isolation.

This tool merges old account data into your current account with a single command.

### Quick Start

```bash
git clone https://github.com/xiaoliuzhuan666/workbuddy-account-migrate.git
cd workbuddy-account-migrate
python3 scripts/migrate.py
```

Interactive wizard — pick your edition (domestic or international), then select accounts by number.

**Other modes:**

```bash
python3 scripts/migrate.py --diagnose              # Diagnose only
python3 scripts/migrate.py --source <USER_ID>      # Specify source account
python3 scripts/migrate.py --intl                  # International edition (~/.workbuddy-ai)
python3 scripts/migrate.py --intl --diagnose       # Diagnose international edition
python3 scripts/migrate.py --rollback <TAG>        # Rollback to backup
```

> **Domestic vs International**: the only difference is the data directory — domestic uses `~/.workbuddy/`, international uses `~/.workbuddy-ai/`. Directory resolution order: `--dir` > `--intl` > auto-detect (`~/.workbuddy-ai` non-empty means international).

### What Gets Migrated

| Data | How | Strategy |
|:---|:---|:---|
| Session history | SQLite `user_id` field | UPDATE to new account |
| Long-term Memory | `~/.workbuddy/memory/{uid}_memory.md` | Append + deduplicate |
| MCP Connectors | `~/.workbuddy/connectors/{uid}/mcp.json` | JSON deep merge |
| Cloud channel mapping | `edge-sync-mapping*.db` → `msg_channel` | v1.6.3: drop the old account's rows so EdgeSync re-uploads under the new account (restored on rollback; `--keep-cloud-mapping` opts out) |

Not migrated (no account isolation): `todos/`, `tasks/`, `skills/`, automations, settings. Per-uid dirs left alone: `inspiration/{uid}/`, `security/{uid}/`, `storage/user-{uid}*`. See the Chinese section for the full boundary table.

Skills, Automations, Settings are global (no user_id) — no migration needed.

### Features

- 🧙 Interactive wizard (pick target & source accounts by number, no user_id needed)
- 🖥️ Cross-platform: storage.json path auto-detected for macOS / Windows / Linux (v1.4)
- 🌍 Domestic / International edition: interactive wizard prompts for edition, or use `--intl` for `~/.workbuddy-ai`
- 🔒 Safe: append-only memory, deep-merge connectors, WAL checkpoint before & after
- 🔍 Authoritative login detection: storage.json first, DB session-count as cross-check (v1.4)
- ✅ Post-migration verification (source user_id must be zero)
- 📊 Usage dashboard: approximate credits, tokens and savings for today / 7 days / 30 days / lifetime, with an activity heatmap, per-project usage, per-model average token speed and a live token/s readout
- 🪶 Zero dependencies (Python 3.8+ only)

### Compatibility

- ✅ WorkBuddy Domestic edition — macOS (tested), Windows / Linux (paths adapted in v1.4)
- ✅ WorkBuddy International edition — Windows (data dir `~/.workbuddy-ai/`, use `--intl`, v1.5, tested)
- ⚠️ WorkBuddy International edition — macOS / Linux (theoretically supported, untested)
- ❌ CodeBuddy CLI (not needed — it uses project-level isolation, not user-level)

> **Domestic vs International**: domestic edition stores data in `~/.workbuddy/`, international in `~/.workbuddy-ai/`. The migration tool auto-detects the directory, or you can pin it with `--intl` / `--dir`.

### Single-session cross-edition migration

To move **one conversation** between editions (domestic ⇄ international), use the second script:

```bash
python3 scripts/migrate_session.py                 # interactive wizard
python3 scripts/migrate_session.py --from domestic --to intl --session-id <ID>
```

- **Close both WorkBuddy clients first** — the script refuses to run otherwise (WAL not flushed + in-memory cache would overwrite your changes).
- Default is `move` (deletes the source after migrating); use `--mode copy` to keep it.
- If the target already has the conversation, you get a diff (last activity / message count / size / last prompt) and a choice: overwrite / skip / cancel.
- Migrates the session row, usage stats, workspace entry **and** the `projects/*.jsonl` transcript — without the transcript the conversation opens empty.
- Platform note: the full cross-edition flow is only tested on Windows (Win 11 + Python 3.13); on macOS, `--list` has been verified against a real domestic-edition fixture (2026-09-21). The script itself is cross-platform — issue reports welcome.

### Automatic account routing

Free models such as **DeepSeek-V4.1-Flash** (`credits: x0.00`) have a daily quota.
The router watches that quota and, when it runs out, switches to another saved
account, **full-merges the old account into the target** (all sessions, groups
merged by name, memory, connectors and cloud channel mappings, with an
automatic backup) and restarts the client so you can continue where you left
off without merging manually afterwards. If the full merge fails it falls back
to handing over just the active conversation.

```bash
python scripts/auto_router.py --status        # quota of every saved account
python scripts/auto_router.py --once          # check once, switch if needed
python scripts/auto_router.py --watch         # instant trigger + fallback checks
python scripts/auto_router.py --once --dry-run
```

The GUI has a matching **🤖 Auto Account Router** tab (routing mode, model,
minimum credit balance, fallback interval, instant trigger, threshold, handoff /
restart / reopen-chat / auto-continue / dry-run toggles, per-account
paid-credit opt-ins, live quota table and log). The monitor remembers whether
it was running and resumes automatically when the GUI is reopened.

#### Routing modes, credit minimum and bidirectional fallback

The router has two explicit modes, selectable in the GUI/CLI (`--mode`) and saved
in `auto_router_config.json`. Both modes share a configurable **minimum credit
balance** (`min_credit_balance`, default **10**; the **Min credits** control in
the GUI, or `--min-credit N` in the CLI). Accounts whose live balance is known
to be below that minimum (or zero) are treated as having no usable paid credits:
they are skipped as paid-model targets and never receive the paid fallback.
Failed balance lookups are treated as unknown, never as below the minimum.

- **Auto router on free quota** (`free_quota`, default) — rotates accounts when
  the free model's daily quota is exhausted. Each saved account can separately
  be opted in to **Paid credit fallback** (GUI checkboxes, or repeat
  `--credit-uid UID`; `--clear-credit-uids` removes all opt-ins). When an
  opted-in account's free quota runs out and its credits are not known to be
  exhausted, the router keeps that account signed in, switches the affected
  conversation to the mapped paid model using credits, restarts the client and
  records the fallback in state (`using_credit`). If the live balance is below
  the minimum, the fallback is skipped and the router rotates accounts directly.
  Accounts that are not opted in rotate on free-quota exhaustion exactly as
  before; a zero credit balance alone never rotates an account whose free quota
  is still usable.
  **Global free → paid fallback:** when *every* saved account's free quota is
  exhausted (the current account plus every free candidate), the router falls
  back to paid credits: if the current account holds at least the minimum
  balance, the affected conversation moves to the mapped paid model on the
  current account (`use_credit`); otherwise the router switches to another
  account holding at least the minimum balance and runs the paid model there
  (`switch` with `credit_target=true`). If no account reaches the minimum and no
  free quota remains, it reports `none`.
- **Auto router on credit** (`credit`) — watches paid credits instead of the
  free quota. A real credit-exhaustion 429, a stale `credit_exhausted` mark, or
  a live balance below the minimum counts as credit exhaustion (balances are
  read from the same billing resource summary as the Credits column, cached for
  45 s per router instance; manual **Check Now** invalidates the cache). If
  another account holds at least the minimum balance, the router rotates to it
  and moves the conversation to the mapped paid model there.
  **Global paid → free fallback:** when every account's balance is below the
  minimum (or zero), the router checks whether the same model is available as a
  free model. If the current account still has free quota for it, the affected
  conversation is moved back to the free model on the same account (`use_free`,
  recorded in `using_free`) without changing the login; if the current account's
  free quota is gone too, the router switches to another account that still has
  free quota and runs the free model there. Once `using_free` is set, the router
  stays on the free model while credits remain low instead of flip-flopping.
  A funded account clears its stale `credit_exhausted` mark and its `using_free`
  entry automatically. If the selected free model has no mapped paid model, the
  router stays put and reports that credit routing is unavailable.

Model mappings are resolved from the client's runtime
`wb-product-config.json` (`ModelRateLimitCap.lines`, using `freeId`, `paidId`
and `allowPaidSwitch`), with built-in fallbacks for the shipped pairs:
`deepseek-v4.1-flash` → `deepseek-v4.1-flash-sg` and `hy4-flash-free` /
`hy4-flash` → `hy4flash`.

The selectable free-model list is **discovered from the WorkBuddy client**
rather than hard-coded. Both UIs read the newest product-config snapshot
(`storage/user-*/scoped/*/wb-product-config.json`, falling back to
`product-snapshots/acc-product-config-v3-*.json` and then
`cache/acc-product-config-v3-*.json`), take the free lines whose
`allowPaidSwitch` is not `false`, and use the newest snapshot only. Legacy keys
(`hy4flash*` / `hunyuan-*`, `-free` suffixes) and display names are normalized;
the paid fallback name is shown as `"<name> (Credits)"`. The built-in pairs above
are used only when no product config exists, so newly enabled free models such
as **Kimi-K3.2-Flash** (`kimi-k3.2-flash` → `kimi-k3.2-flash-paid`) appear
without a code change.

The router distinguishes the two 429 signatures from
the client log by `error_subcategory`/message rather than only the model id,
because the client can log the free model id even for a paid request:
`quota_token_limit` / "usage exceeds frequency limit" is free-quota exhaustion,
while `quota_balance_exhausted` / "Credits exhausted…" is paid-credit
exhaustion.

```bash
python scripts/auto_router.py --status
python scripts/auto_router.py --mode credit --once
python scripts/auto_router.py --mode free_quota --credit-uid <account-uid> --save
python scripts/auto_router.py --clear-credit-uids --save
python scripts/auto_router.py --min-credit 10 --save
```

`--status` prints the active mode, mapped paid model, minimum credit balance,
using-credit / using-free / credits-exhausted state, and marks opted-in
accounts with `[credits]`.
The conversation model is updated in `sessions.model` (and recorded in
`session_model_switch_events` when the client has that table) before the client
restarts. If a particular WorkBuddy client build does not resume a conversation
in the mapped paid model, select that model manually after reopening. The
fallback/credit state is persisted in `auto_router_state.json`
(`using_credit`, `using_free`, `credit_exhausted`); marks are cleared
automatically once a live balance recovers to at least the minimum, and you can
also remove a UID entry manually to force the account back into rotation.

**Daily credit check-in and balances.** The same tab shows a **Credits** column
with every saved account's current credit balance and a **Check-in** column
with its daily check-in result. **Refresh Credits** reloads balances from the
billing resource summary; **Daily Check-in** checks each saved account's
status, claims today's check-in only when the activity is active and the
account has not checked in yet, then refreshes all balances. Already checked
in, inactive/not eligible, delayed-credit and failed states are reported per
account without blocking the others. Saved `*.info` access tokens are decrypted
in memory only, using the client's at-rest key payload read read-only from the
running WorkBuddy process (Windows; the client must be running). Tokens and
keys are never logged or written to disk, and Chinese server messages are never
shown (they are replaced with English text). This feature only calls the
billing API and does not touch conversations or restart the client.

Detection is event-driven: the client log is tailed every 100 ms with an
incremental parser (only newly appended bytes are read) and a new HTTP 429
quota record for the configured model triggers a check immediately; evidence
that arrives while a check is already running is kept for the next tick
instead of being swallowed. The fallback interval is only a safety net for
state changes that do not write a new log line. Each record also carries the
`conversation_id`, so the router hands over (and later reopens) the exact chat
that hit the limit.

After the restart the client is started with the edition's chat deep link
(`workbuddy-ai://chat/<id>` for the international client, `workbuddy://chat/<id>`
for the domestic one; the scheme is picked from the installed protocol handler
because the wrong scheme is silently ignored). The router then waits until the
window reports that exact conversation is open, so it never sends into a
different chat. It also waits for the composer's ready marker and for the chat
history to finish loading (the message list is no longer busy or hydrating and
its content is revealed, held stable for a short settle window) before typing
and submitting, because the client rejects messages sent to a conversation that
is still loading. With **Auto-continue task** enabled the client is also started
with a local debugging port (`WORKBUDDY_REMOTE_DEBUGGING_PORT`); the router
writes the continue message through the app's own prefill channel and submits
it with a real Enter key press through the DevTools protocol (send-button
fallback). The Slate placeholder is not mistaken for a draft. If the
conversation was not active recently, or the 429 came from another chat, the
message is not sent.

Quota detection: the router trusts a real HTTP 429 quota error written to the
client log (`logs/<date>/*.log`, `"error_category":"quota"` for the configured
model) and matches it against the account's
`storage/user-<uid>-*/scoped/*/model-rate-limit-cap` by time and reset instant.
A genuine cap is written about a second after the 429, so the write must fall
within 10 seconds of the matched record. The cap file alone is **not** treated
as exhaustion: the client also rewrites it when a conversation is opened, so a
freshly activated account inherits the previous account's "used up" timestamp
from a handed-off conversation. Accounts genuinely exhausted in the same
rate-limit window share the same `resetAt`, so reset instants do not identify
an owner; only a cap rewritten after activation that matches a 429 from before
that activation is dropped as inherited. The active account is also checked
directly for a 429 logged after it was activated, and a fresh live 429 overrides
any older inherited evidence. If a numeric `remaining` field appears it is used
first, enabling `--margin N` proactive switching. Switches are rate-limited by
a 300 s cooldown. The optional `max_switches_per_day` cap is disabled by
default (0); when set, it counts switches since local midnight rather than a
rolling 24-hour window.

> A switch restarts WorkBuddy and interrupts the in-flight AI turn. The router
> moves the conversation to the new account, reopens it and (optionally) sends a
> continue message; it does not replay the interrupted answer itself.

Queued prompts and the restart: WorkBuddy keeps queued follow-up messages in
renderer memory, not in the database or the conversation transcript. After a
terminal 429 the client immediately drains the rest of that queue as separate
turns, each of which hits the same exhausted account and leaves another error
bubble. The router reacts to the 429 in a fraction of a second (100 ms
watcher, warm account cache) and force-closes the client through the Win32
API instead of a slow per-process `taskkill` loop, so the next queued prompt
is not dispatched. Any prompt that was already sent is aborted with the
client; prompts that were still queued are not replayed after the switch —
the reopened conversation is resumed by the auto-continue message, and the
restarted client starts with a fresh, empty queue. Log files are tracked
incrementally by byte position and file identity, so a busy multi-megabyte
log is never re-parsed from the start while new 429 lines are arriving.

### Usage dashboard

The **📊 Usage Dashboard** GUI tab reads local conversation transcripts and
client logs read-only (`projects/**/*.jsonl` under both `~/.workbuddy-ai` and
`~/.workbuddy`, plus the last 30 days of `logs/<date>/*.log`) and rolls usage up
by local day, by model and by project. For **today**, the **last 7 days**, the
**last 30 days** and **lifetime** it shows:

- approximate credit usage (recorded paid credits plus the estimated value of free calls)
- token usage (new input, cached input and output)
- approximate savings in dollars

It also includes a GitHub-style 12-month activity heatmap (switchable between
credit value and tokens, with per-day tooltips), a **Usage by Project** table
(calls, tokens, credits and savings grouped by each transcript's `cwd`, falling
back to the transcript folder name when `cwd` is empty), a **per-model** table
with average output speed and a recent-days table. Paid calls use the `credit`
recorded in each transcript; free calls (`credit = 0`) are valued with DeepSeek
Flash rates fitted from paid calls (`17.6617` credits / 1M uncached input,
`0.375` / 1M cached input, `69.8309` / 1M output), and dollars use
`117 credits ~= $1`. All values are approximate, not an official bill.
Transcripts are de-duplicated by message id so copied sessions count once.

**Model speed and live token/s.** Per-model speed aggregates successful
`agent.model_call.completed` events from the last 30 days of client logs
(`model`, `output_tokens`, `duration_ms`, `time_to_first_token_ms`). Each model
shows end-to-end output throughput (`output tokens / full duration`), a tooltip
with throughput after the first token (`output tokens / (duration - TTFT)`), and
average TTFT. The **Live Token Speed** card tails the newest client log every
2 seconds and shows the latest completed local call: model, end-to-end tok/s,
output tokens, duration, TTFT, post-TTFT speed and how long ago it finished
(within 30 seconds is labelled Live, otherwise Idle). It is a latest
completed-call sample, not an invented streaming token counter; if no log call
exists yet it shows an empty state.

`Refresh Usage` (or F5) rescans; results are cached under
`%LOCALAPPDATA%\WorkBuddyAccountRotate\usage_dashboard_cache.json` (cache
format v2, invalidated when transcript or log sizes/mtimes, rates or the local
timezone change). Scans run in the background and never modify conversations,
logs or the database.

### Native Rust desktop app (WorkBuddy Quest)

A native Rust port of the desktop tool lives in `rust_app/` as the
`workbuddy-quest` binary. It is a single matte-dark **Nori UI** eframe window
(leaf green `#6da34d`, Nunito 500–700, hairline borders, squircle radii, no
mascot, no gamification) that covers the same feature set as the Python GUI
while sharing the same local data (`saved_accounts/`, labels, router
config/state/logs) and WorkBuddy data directories. The Python CLI, GUI and
tests remain intact.

```bash
cd rust_app
cargo run --release          # build and launch the desktop app
cargo test                   # 59 offline unit tests
```

Requirements: a recent stable Rust toolchain (tested with `rustc 1.98.1`,
Windows `x86_64-pc-windows-msvc`); the first build downloads crates from
crates.io.

The same binary also accepts the Python tool's account-switching CLI flags
(the windowless release build attaches to the parent console so output shows
up in PowerShell / cmd); the edition and custom directory come from the saved
Router settings, matching the desktop app:

```powershell
workbuddy-quest --help                    # -h: usage summary
workbuddy-quest --list-accounts           # -l: saved switchable logins, quotas and Last Used
workbuddy-quest --switch <email_or_uid>   # -s: make a saved login active and restart WorkBuddy
workbuddy-quest --version                 # -V: print the compiled version
workbuddy-quest --check-update            # check GitHub Releases without installing
workbuddy-quest --update                  # download, verify and install the latest release
```

#### Automatic updates from GitHub Releases

WorkBuddy Quest checks the GitHub Releases in
`Astra123489/workbuddy-account-migrate` for a newer semantic version and can
update itself on every device without manual reinstalls. The
check uses the GitHub Releases API first and falls back to the public
`/releases/latest` redirect when the API is rate-limited. Release tags must
match `rust_app/Cargo.toml` (for example `v1.2.0`); versions are compared
numerically, so `1.10.0` is newer than `1.9.9`.

When a newer release is available, the updater prefers the x64 MSI (falling
back to another MSI, then the portable
`workbuddy-quest.exe`), downloads it into a temporary folder, and verifies its
SHA-256 digest from the GitHub API asset digest or the release's
`SHA256SUMS.txt`. Installation is handed to a detached `apply-update.cmd` that
waits for the running process to exit, installs the MSI per-user with
`msiexec /i ... /qn /norestart` (or replaces the portable executable), relaunches
WorkBuddy Quest and deletes the temporary installer/script. The app itself exits
only after the helper has been started.

Settings live in `update_config.json` next to the router config:

- `auto_check` (default `true`) — check on startup and every 6 hours while the
  app is running.
- `auto_install` (default `true`) — download, verify and install an available
  update automatically during background checks. Release builds do this
  silently; debug builds only report the update unless
  `WORKBUDDY_QUEST_DEV_AUTO_UPDATE=1` (or `true`) is set.

Both options can be toggled in the **About** modal. The sidebar **Updates**
button / HUD update pill opens About with manual **Check Now** and **Install
Update** actions. The same logic backs `workbuddy-quest --check-update` and
`workbuddy-quest --update` for scripted installs. Only update from releases you
trust; the checksum verification rejects a download whose published digest does
not match.

#### Windows MSI installer

The `rust_app/installer/` folder contains a WiX Toolset v3 definition
(`workbuddy-quest.wxs`) and a build script that produces a per-user x64 MSI
with the app icon, license page, Start Menu shortcut and Apps & Features
entry (no administrator rights required; installs to
`%LOCALAPPDATA%\WorkBuddy Quest`):

```powershell
cd rust_app\installer
.\build_msi.ps1                     # uses WiX from PATH / WIX / default install dir
.\build_msi.ps1 -WixPath C:\path\to\wix314   # or point at WiX v3.14 binaries
.\build_msi.ps1 -Version 1.1.0 -SkipCargoBuild
```

The script builds the release binary with the static C runtime
(`RUSTFLAGS=-C target-feature=+crt-static`) so the installed exe has no
Visual C++ redistributable dependency, then writes
`output\WorkBuddyQuest-<version>-x64.msi`. Requires WiX Toolset v3.14
(`candle.exe` / `light.exe`; download:
<https://github.com/wixtoolset/wix3/releases/tag/wix3141rtm>). Build
intermediates (`build/`) and the MSI (`output/`) are git-ignored.

Silent install/uninstall for testing:

```powershell
msiexec /i WorkBuddyQuest-1.0.1-x64.msi /qn /norestart
msiexec /x WorkBuddyQuest-1.0.1-x64.msi /qn /norestart
```

**Release automation.** `.github/workflows/release.yml` runs when a `v*` tag is
pushed (or manually via `workflow_dispatch`). It verifies that the tag matches
`rust_app/Cargo.toml`, builds the static-CRT release binary, downloads WiX 3.14,
builds the per-user x64 MSI, generates `SHA256SUMS.txt` for the MSI and portable
exe, smoke-tests `workbuddy-quest.exe --version`, and on tag pushes publishes the
MSI, exe and checksums as a GitHub Release. Those published releases are what
the automatic updater installs on other devices.

Tabs in the app:

- **Usage Dashboard** — approximate credits, tokens and savings for today /
  7 days / 30 days / lifetime, the 53-week activity heatmap (credits or
  tokens), a live token-speed card refreshed every 2 seconds from the latest
  completed client-log call, and per-model / per-project / recent-day tables
  (including average tok/s, post-TTFT tok/s and TTFT per model). Paid calls use
  the recorded `credit`; free calls are estimated with the fitted DeepSeek Flash
  rates (`17.6617` credits / 1M uncached input, `0.375` / 1M cached input,
  `69.8309` / 1M output) and dollars use `117 credits ~= $1`. All figures are
  estimates, not official billing data.
- **Full Account Merge** — edition/custom-dir diagnostics, saved-account
  table with one-click login switching and label editing, merge direction
  and account migration with backup/rollback.
- **Single Session** — browse/search sessions with preview, pick source and
  target editions (defaults to the current edition -> the other edition),
  choose move/copy and conflict policy, migrate, and roll back from precise
  session backups.
- **Tasks & Todos** — list per-session task records and restore missing tasks
  or generate task-create commands.
- **Backups & Rollback** — browse full-account and session backups, inspect
  the selected backup and restore it.
- **Router & Credits** — auto account router settings (routing mode: auto
  router on free quota / auto router on credit, model, fallback interval,
  instant trigger, safety margin, handoff/restart/reopen-chat/auto-continue/
  dry-run toggles, cooldown, daily switch cap), per-account **paid credit
  fallback** opt-in checkboxes, live status banner with target model,
  per-account quota table and the monitor (persisted and resumed on restart),
  plus daily credit balances and one-click check-in for every saved account.

Notes:

- All UI text and error messages are English; server messages containing
  Chinese characters are never shown.
- Credit balance/check-in decryption reads the client's at-rest key payload
  read-only from the running WorkBuddy process on Windows. Tokens and keys
  stay in memory and are never logged or written to disk; failures show a
  clear English message.
- The router monitor can be started/stopped from the UI and resumes if it was
  running when the app closed. The Rust implementation follows the same quota
  evidence rules as the Python router (real HTTP 429 log records matched to
  rate-limit cap files, inherited-cap filtering, cooldown and daily cap).
- `WORKBUDDY_MIGRATE_ROOT` and `WORKBUDDY_MIGRATE_HOME` environment variables
  can point the app at a custom project root or WorkBuddy home (used for
  fixtures and tests).
- Saved logins are discovered from both the WorkBuddy 5.13+ relocated auth
  directories (`~/.workbuddy/auth` and `~/.workbuddy-ai/auth`) and the legacy
  platform `CodeBuddyExtension/Data/Public/auth` directory. Account switching
  writes to whichever directory the installed WorkBuddy build actually uses,
  detected via its active `.info`, `.logged-out` or `.migrated` markers.
  `WORKBUDDY_AUTH_DIR` can override the credential directory for portable or
  test setups.
- The interface embeds **Nunito** (Regular, Bold, ExtraBold and Black, each
  with an extended subset), Copyright 2014 The Nunito Project Authors
  (<https://github.com/googlefonts/nunito>), licensed under the SIL Open Font
  License 1.1. The license text ships in `rust_app/assets/fonts/OFL.txt`.

### Changelog

#### WorkBuddy Quest 1.7.2 (2026-12-26)

- **Header account pill no longer shows a false "Exhausted"**: the header
  availability pill and the free/paid pill now follow the same evidence as
  the Auto Router **Accounts & Credits** table. When a conversation is handed
  off to a new account, WorkBuddy copies the previous account's rate-limit
  cap into the new account's client storage; the router already drops that
  cap as *inherited* (table shows **Available**, evidence `inherited-cap`),
  but the header read the client cap file directly and reported **Exhausted**
  even though the free quota was being used normally.
  - With a router snapshot for the selected model, the header now mirrors the
    table's state. A newer local cap (a different reset instant than the
    inherited one) or a genuine cap hidden under Quest's credit-mode mark
    still counts as exhausted; without a snapshot the client cap file remains
    the fallback.
  - Inherited caps are now dropped for **every** model in the snapshot, not
    only the router's tracked model, so the header stays right when the open
    conversation uses a different model than the router.
  - **Quota sync no longer shares inherited caps**: the gist upload skipped
    entries whose 429 predates the account's activation, and stale entries
    already published for such an account/model/reset are pruned from the
    gist on the next sync (so the laptop stops showing the account as
    exhausted too).

#### WorkBuddy Quest 1.7.1 (2026-12-26)

- **Usage Dashboard: removed the duplicate period cards**: the original
  Today / Last 7 days / Last 30 days / Lifetime row above the **PC + Laptop
  Usage** card showed the same numbers as the card's **This PC** tab, so that
  row is gone. The **PC + Laptop Usage** card is now the single period
  summary at the top of the dashboard (This PC / Laptop / Combined tabs), and
  the savings callout and the rest of the page are unchanged.

#### WorkBuddy Quest 1.7.0 (2026-12-26)

- **Usage Dashboard: PC + Laptop usage with This PC / Laptop / Combined tabs**:
  the dashboard now has a **PC + Laptop Usage** card right under the period
  cards. It shares each machine's daily credit/token totals through the same
  private GitHub Gist used by the quota-cap sync (`workbuddy-usage.json` in
  the same gist, written with the `gh` CLI login), keyed by hostname, so the
  separate usage of your PC and laptop no longer has to be added up by hand.
  - **This PC** shows the live local report, **Laptop** shows the other
    device's synced totals (hostname and sync time shown as pills; newest
    other device first when more than one is connected), and **Combined** sums
    this PC plus every other synced device per calendar day for Today, Last 7
    days, Last 30 days and Lifetime (credits, paid/free split, calls, tokens,
    savings).
  - Only aggregate daily totals are published (no transcripts, prompts,
    project names or account data). The card has a **Sync now** button, a
    **Share usage totals through GitHub Gist** toggle, the last usage-sync
    time, and an error pill when `gh` is missing or not signed in.
  - The merged document is cached in `usage_sync_cache.json`, so the other
    device's numbers show immediately on launch before the background sync
    finishes. Syncing runs automatically after a usage scan (and every 5
    minutes while the dashboard is open) when the gist is connected.
  - The quota-sync card's description now mentions that the gist also carries
    the per-device usage totals.

#### WorkBuddy Quest 1.6.1 (2026-12-26)

- **Header account status now reflects the selected model's free quota** (not
  the paid-credit balance): the **Available / Exhausted / Unknown** pill next
  to the signed-in account used to be driven by the credit balance, so the
  header could say "Available" while the Auto Router **Accounts & Credits**
  table showed the account's free quota for the model as exhausted. The pill
  now uses the same evidence as that table for the model selected in the
  WorkBuddy client:
  - the router's account snapshot (cap state, client-log 429 events, synced
    caps from the GitHub Gist quota sync, remaining counts), plus
  - the client's own cap file for freshness, including a genuine cap that
    Quest's credit-mode mark preserved in `model-rate-limit-cap.quest.json`.
  - The hover text names the model the state belongs to ("Free quota for
    DeepSeek-V4.1-Flash is exhausted on this account · resets …"). Models
    without a free line (for example `auto`) show **Unknown** instead of a
    credit-based guess, and the model block shows a muted "Free quota" pill
    while the state is unknown.
  - The second header line stays the paid-credit balance ("N credits left",
    now in gold; "Credits unavailable" in red), so free-quota state and paid
    credits are no longer conflated.

#### WorkBuddy Quest 1.6.0 (2026-12-26)

- **Header shows the selected model and whether it runs on free quota or paid
  credits**: the top HUD now has a model block right after the account: the
  selected model name (from the live WorkBuddy composer when its debug port is
  reachable, otherwise the account's latest conversation, otherwise the Auto
  Router model), a green **Free quota** / gold **Paid credits** pill, and a
  switch button next to it.
  - On free quota the button reads **Use credits** (gold); on paid credits it
    reads **Use free quota** (green). Pressing it moves that conversation to
    the other side of WorkBuddy's paid line: Quest closes the client, writes
    the conversation's model and the matching per-account cap mark (or clears
    it), reopens the same conversation in WorkBuddy, and never sends a
    continue prompt.
  - The button is disabled with a hover reason when the other side is not
    available: **no paid credits on the account** (or the balance is still
    unknown / unavailable), **free quota exhausted** (shows the reset time),
    WorkBuddy is still answering, dry run is on, or no conversation exists yet.
    Models without a free/paid pair show a muted "No credit line" pill instead
    of a button.
  - A genuine free-quota cap that the credit-mode mark overwrites is now
    remembered in a small sidecar next to WorkBuddy's cap state
    (`model-rate-limit-cap.quest.json`), so the header keeps reporting the free
    quota as exhausted while credits are forced, and the genuine cap is
    restored when the mark is cleared. Clearing never removes a cap entry Quest
    did not write.
  - The current account's credit balance is refreshed in the background (every
    60 s, and immediately after the signed-in account changes) so the switch
    button's enabled state is not stale.

#### WorkBuddy Quest 1.5.1 (2026-12-26)

- **Auto router on credit keeps using credits on the new account**: after a
  credit-mode account switch, WorkBuddy Quest now makes sure the moved
  conversation keeps running on the **paid (credits) model** even when the new
  account's free quota is available. WorkBuddy treats a free model and its
  paid twin as one "paid line" and silently maps a stored paid model id back
  to the free model whenever its per-account cap state says the free line has
  quota left (the model selector resolves `kimi-k3.2-flash-paid` to
  `kimi-k3.2-flash`, and the next send persists the free model). Quest now
  writes the matching "free line used up + opted in" entry into the target
  account's cap state (`storage/user-<uid>-personal/scoped/<scope>/model-rate-limit-cap.json`)
  before the client starts, so the client resolves the paid line to the paid
  model and the conversation stays on credits. The entry carries a
  `questCreditMode` marker that Quest's own quota detection and quota sync
  ignore, so it is never mistaken for a real free-quota cap.
  - Moving the conversation to the free model (credit fallback / free-quota
    switch) clears the mark again, and switching the router away from credit
    mode or changing the tracked model clears it on every saved account, so
    free quota is used normally there.
  - As a second safeguard the router's continue prompt re-applies the target
    model through the client's composer (`api.setModel`) right before sending,
    and a model guard does the same for conversations the router reopens
    without auto-continue, so a message typed by hand also runs on the paid
    model.

#### WorkBuddy Quest 1.5.0 (2026-12-25)

- **"Restart client with automation" no longer closes both apps**: the button
  now starts a detached relaunch helper (which sets the debug port and reopens
  the queue's conversation) *before* the client is killed, so WorkBuddy always
  comes back even if Quest itself is terminated together with it. When Quest
  lives inside WorkBuddy's kill-on-close job object (started from WorkBuddy or
  its terminal), clicking the button first hands the restart to a detached copy
  of Quest instead of killing the client in place; if that detach is not
  possible the button refuses with a clear message rather than closing both
  apps. Covered by new unit tests for the generated helper scripts and the
  detach budget.
- **Settings → Pages (visible sidebar pages)**: a new **Pages** button under
  Quick Actions opens a "Visible Pages" dialog where every tool (Usage
  Dashboard, Account Merge, Session Migration, Tasks & Todos, Prompt Queue,
  Backup Vault, Auto Router) can be shown or hidden. Hidden pages disappear
  from the sidebar (their data is untouched), the last visible page cannot be
  hidden, and the choice is saved to `ui_settings.json` in the Quest app
  folder so it survives restarts.
- **"Add to conversation" quotes your selection**: with text selected in a
  WorkBuddy reply, pressing **Add to conversation** in the Prompt Queue now
  quotes exactly that selected text as an inline quote chip (message id and
  exact start/end offsets are read from the live page selection, including
  WorkBuddy's overridden `Selection#toString`), with no picker popping up. Only
  when nothing is selected in a reply does the reply picker open, now with a
  line explaining why ("No text was selected in a WorkBuddy reply…") and
  Refresh / Close buttons.

#### WorkBuddy Quest 1.4.3 (2026-12-25)

- **Paste to WorkBuddy (per queued prompt)**: every queued prompt (Pending,
  Cancelled or Failed) now has a **Paste to WorkBuddy** button next to Remove /
  Retry. It places that prompt into the currently open WorkBuddy prompt box
  **without sending it** — text, attachments (uploaded through the client's
  attachment provider), quoted replies and their order are restored — and
  focuses the composer so you can edit it in WorkBuddy before sending or
  copying it back. Works for both kinds of queued items: drafts captured with
  "Copy from WorkBuddy" (raw blocks + references replayed verbatim) and
  prompts written in Quest's own composer (rebuilt from segments). The box is
  left untouched if it already contains text (a toast explains why), and the
  paste path never calls the client's send action.

#### WorkBuddy Quest 1.4.2 (2026-12-25)

- **Copy from WorkBuddy**: write the prompt in WorkBuddy's own prompt box —
  with its native attachments, "Add to conversation" quotes, drag ordering and
  anything else the client supports — then press **Copy from WorkBuddy** in the
  Prompt Queue tab. Quest reads the client's draft (blocks + message-quote
  references) through the debug port, queues it verbatim, and clears
  WorkBuddy's prompt box so the queue can drive it. When the queued prompt is
  sent, the captured blocks and references are replayed into the target
  conversation's composer unchanged (`setBlocks` + `addReference` + the
  client's own send action), so the message is exactly what you composed in
  WorkBuddy. The in-Quest composer (inline chips) remains as the fallback for
  writing prompts without the client.
  - Queue items captured this way show the text preview plus file / quoted
    reply badges and the note "Copied from WorkBuddy's composer (...)".
  - Errors are reported as toasts/log lines (debug port not reachable, prompt
    box empty, attachment still processing, ...).

#### WorkBuddy Quest 1.4.1 (2026-12-25)

- **Prompt Queue composer now matches WorkBuddy's composer layout**: the
  prompt is one inline text flow with chips embedded in it — attached files
  and quoted replies sit *inside* the text (text before and after a chip),
  not on a separate row. Chips are repositioned by **dragging** them anywhere
  in the text (a drop caret shows where they land, the original spot shows a
  placeholder) and removed by hovering the chip, which turns its icon into a
  cross — no arrow buttons. Typing, Backspace/Delete (which also removes the
  chip next to the caret), arrows, Home/End, paste and Ctrl+Enter all work on
  the inline document; attachments and quotes are inserted at the caret, the
  same way WorkBuddy inserts its phrase chips.
- **Quest no longer closes when switching accounts**: when Quest was started
  from inside WorkBuddy's process tree (WorkBuddy's terminal, a tool process,
  a chat link...), killing WorkBuddy for an account switch also killed Quest
  through WorkBuddy's kill-on-close job object / tree kill. Quest now detects
  at startup that it is inside a WorkBuddy descendant chain or a kill-on-close
  job and relaunches itself detached outside that tree; the kill path also no
  longer uses `taskkill /T` on one of its own ancestors. If Quest still ends
  up in a kill-on-close job (nested jobs, e.g. inside a sandboxed shell), the
  Activity Log says so at startup so it is visible instead of mysterious.
  New unit tests lock this in: WorkBuddy ancestor detection (direct parent,
  multi-level chain, shell-launched chain, lookalike names, cycles, dead
  parents), relocation decision (ancestor, kill-on-close job, detached marker),
  `taskkill` never tree-killing own ancestors, and the relaunch script.
- **File picker diagnostics**: if the Windows file dialog helper fails, the
  Activity Log now shows its exit code / error instead of silently reporting
  "closed without choosing a file".

#### WorkBuddy Quest 1.4.0 (2026-12-25)

- **Prompt Queue composer matches WorkBuddy's composer**: the "Add a prompt"
  box is now an ordered document of text, attached files and quoted replies,
  delivered into WorkBuddy's own composer through its draft-block input API
  (the same blocks, attachment upload and message-quote references the real
  composer uses) instead of typing plain text:
  - **Attach files** — text files, PNGs/images and other files (up to 25 MB
    each) are copied into Quest's app folder and uploaded by the client's own
    attachment provider when the prompt is sent, so the agent receives real
    attachments (inline images, file blocks), not a description of them.
  - **Add to conversation** — pick a reply rendered in the open WorkBuddy
    chat; Quest adds the same `message-quote` reference chip that WorkBuddy's
    own *Add to conversation* creates (quote text + source message id), and
    the quoted text is prepended to the prompt exactly like WorkBuddy does.
  - **Position chips freely** — chips can be moved before/after neighbouring
    blocks (including across text segments) or removed, so the sent document
    keeps the order you arranged: text → file → quote → text, etc.
  - Text-only prompts keep the existing prefill + Enter path as a fallback;
    prompts with attachments or quotes use the input API, wait for uploads to
    finish, verify the draft was applied and then send through the client's
    own send action (`api.send()`), so WorkBuddy's normal queue/limits apply.
  - The queued list shows file/quote badges per prompt; removing or clearing
    finished prompts deletes Quest's copies of their attachments.

#### WorkBuddy Quest 1.3.0 (2026-12-25)

- **Prompt Queue (Quest-side prompt queue)**: queue prompts in Quest instead of
  WorkBuddy — WorkBuddy's own queue fires every queued prompt at once when a
  model quota is exhausted (and sometimes drops them). The new **Prompt Queue**
  tab keeps the queue in Quest and drives the open conversation through the
  client debug port, one prompt at a time:
  - **Success** — the turn finishes with no quota error → the prompt is marked
    Done and the next queued prompt is sent.
  - **Quota exhausted** — a `quota_token_limit` / `quota_balance_exhausted`
    429 for the conversation is detected → the auto router runs its normal
    flow (switch account / use credits / back to free), Quest waits for the
    client to restart, sends the continue prompt itself (the router's generic
    continue is suppressed while a queued prompt is in flight) and keeps the
    same prompt in flight until the resumed turn completes.
  - **User cancelled** — the client logs `runner.run DONE ... cancelled=true`
    → the prompt is marked Cancelled and the queue pauses so you can Retry it
    or Resume.
  - **Failed** — send errors, the client closing/crashing, or repeated quota
    interruptions pause the queue with the reason.
  - UI: Start / Pause / Resume / Stop, add-prompt box (Ctrl+Enter), per-item
    status (Pending / In flight / Done / Cancelled / Failed) with Retry /
    Remove, Clear finished, target conversation, pause reason callout, and
    **Restart client with automation** for a client started without the debug
    port. Queue state persists in `prompt_queue.json` in the app folder. The
    queue waits for a running turn to finish before sending the next prompt.

#### WorkBuddy Quest 1.2.0 (2026-12-25)

- **Cross-device quota sync through a private GitHub Gist**: WorkBuddy only
  learns that a free model is exhausted on the machine that hit the 429 (it
  writes the reset instant to a local `model-rate-limit-cap` file; the client
  has no quota-status API — only paid credit balances come from the server).
  Quest now merges its local cap files with a small JSON document stored in a
  private GitHub Gist (`workbuddy-quota-caps.json`), using the `gh` CLI login:
  it pulls the gist, merges the newest reset per account + model, publishes
  new local caps, and treats synced future resets as exhaustion evidence
  (`synced`) in the Accounts & Credits table and in the router's decisions.
  The first sync creates the secret gist; another PC signed in to the same
  GitHub account reuses it automatically. New **Cross-device quota sync** card
  in the Auto Router tab (toggle, Sync now, gist id, last sync time, errors).
  Syncs on startup, on demand, and every 5 minutes while the monitor runs.
  Settings live in `quota_sync.json`, the last merged caps in
  `quota_sync_cache.json` (app folder). Requires the GitHub CLI (`gh`) to be
  installed and authenticated (`gh auth login`) on each machine.

#### WorkBuddy Quest 1.1.7 (2026-12-24)

- **Fixed exhausted models showing as "Available"**: a `model-rate-limit-cap`
  entry that only carries a future `resetAt` (Kimi-K3.2-Flash does this) is
  matched against the 429 log event that produced it. The match required the
  cap file's modification time to be within 10 seconds of the 429, but the
  WorkBuddy client can rewrite the cap file minutes later (e.g. when the
  account signs in again), so the cap was ignored and every account showed
  Kimi as available. Matching now falls back to the newest 429 from the same
  reset instant that happened before the cap file was last written; the reset
  must still agree, so inherited/stale caps are still ignored. Python bridge
  mirrors the same rule.

#### WorkBuddy Quest 1.1.6 (2026-12-24)

- **Fixed tracked-model selection reverting to DeepSeek on some accounts**:
  WorkBuddy's hosted product config can lag per signed-in account (e.g. the
  current account's config lists only 2 rate-limit lines, while another
  account's config lists 4 including Kimi-K3.2-Flash). The model registry only
  read the single newest config, so Kimi disappeared from the choices whenever
  the client was on an account with the older config, and the saved config was
  sanitized back to DeepSeek-V4.1-Flash. The registry now merges all product
  configs newest-first: the newest config still wins for duplicate model ids,
  but models that only exist in an older per-account config stay available.

#### WorkBuddy Quest 1.1.5 (2026-12-24)

- **Fixed the false "Account switch failed" toast**: the Router tab's 10-second
  status refresh only *evaluates* the router (it never switches). When the
  decision was "switch ready" the UI treated the missing `switch_ok` field as a
  failed switch and popped an error toast on every refresh and every Check Now
  while a switch was pending. Toasts now appear only for real switch attempts
  (`switch_ok` present); a ready-to-switch status shows as "Switch ready" in
  the Router Status card. Real failures are also written to the Activity Log.
- **Settings changes reach the running monitor immediately**: selecting a
  different tracked model or routing mode in the Router tab now pushes the new
  config to the monitor thread (and refreshes the status card) right away,
  instead of waiting for Save Settings — previously the monitor kept watching
  the old model while the status card used the new one.

#### WorkBuddy Quest 1.1.4 (2026-12-24)

- **Fixed "Auto router on credit" never sticking / never switching**: the
  installed app resolved its app root to `C://` whenever its working directory
  was under the user profile, because `C://Scripts` and `C://saved_accounts`
  matched the loose project-root probe. Router config and state were then read
  from / written to the drive root (`C://auto_router_config.json`), where
  saving silently failed — so the routing mode fell back to free-quota on every
  launch and the monitor did not auto-resume. Project-root detection now
  requires the real checkout layout (`gui_app` + `scripts`/`rust_app`, or a
  saved app folder with config + labels) and never accepts a drive root; the
  installed app uses its own folder (`%LOCALAPPDATA%\WorkBuddy Quest`) for
  config, state, labels, saved accounts and logs. Config/state save failures
  are reported in the Router tab instead of being swallowed.
- **Free-quota routing now reacts to a credit-exhausted 429 on the tracked
  model**: when the client falls back to paid credits for the tracked free
  model and the balance is empty (a `quota_balance_exhausted` 429 with no
  free-quota cap file), the account is treated as exhausted and the router
  rotates to another free-quota account or a funded account instead of staying.
- **Credit routing keeps the "using paid model" mark** while the free quota is
  available, so the paid-model window is tracked from the switch time until the
  balance recovers or another account takes over.

#### WorkBuddy Quest 1.1.3 (2026-12-24)

- **Merged Accounts & Credits table** (candidate 02 — Grouped two-tier header):
  the separate "Saved Accounts & Quota" and "Daily Credits & Check-in" tables in
  the Auto Account Router tab are now one table with a two-tier header —
  **Identity** (Account, Active), **Free quota** (State, Remaining, Resets,
  Evidence), **Paid credits** (Balance, Plan) and **Daily check-in** (Checked in
  today, Check-in state, Streak, Daily credit) plus a Detail column. Each
  account appears once with its free-quota state, paid balance and check-in
  status side by side; the active account row is accent-tinted and rows show a
  soft hover wash, hairline separators, avatars and Nori badges. The table
  scrolls horizontally when the window is narrow.
- **Total credits summary**: a stat strip above the table shows the sum of all
  known paid credit balances across saved accounts ("Total credits", e.g.
  `3,890.69 cr`), plus how many accounts have free quota available for the
  tracked model and how many checked in today.

#### WorkBuddy Quest 1.1.2 (2026-12-24)

- **Top bar shows the current account**: email, remaining paid credits and an
  Available / Exhausted / Unknown badge, refreshed on startup, credit refresh
  and after an account switch. The balance line turns accent green when credits
  remain and danger red when the balance is zero or below.

#### WorkBuddy Quest 1.1.1 (2026-12-24)

- **Removed gamification UI**: no more XP, levels, streaks, Daily Quests card,
  quest rows, "Quest Path" or "Power-ups" wording. The top HUD is a compact
  header with the brand and client status pills only; the sidebar sections are
  **Tools** and **Quick Actions**; action completions show normal success
  toasts instead of XP popups. Dashboard still shows usage, savings, live token
  speed, heatmap and breakdowns.
- Added `candidate.html` in the repo root: 24 selectable Nori UI design
  candidates for the upcoming merged Accounts + Credits table (choose one before
  the table merge is implemented).

#### WorkBuddy Quest 1.1.0 (2026-12-24)

- **Nori UI theme**: replaced the chunky Duolingo-style skin with the **Nori UI**
  design system (`Astra123489/nori-ui` v0.3.0) — matte near-black neutral
  surfaces, leaf green `#6da34d` accent, Nunito 500–700 sentence-case
  typography, hairline borders, squircle radii, ring + ledge controls. Ported
  Nori's Button, IconButton, Input, Select, SegmentedControl, Checkbox,
  Switch-style rows, Badge/Keycap, Card/Panel, Modal/Dialog, Toast,
  ProgressBar, Table, EmptyState, LogConsole, Sidebar and Toolbar styling into
  the egui widget layer (`rust_app/src/ui/theme.rs`, `widgets.rs`), and
  converted UI labels to sentence case.
- **No more flashing console / PowerShell windows**: every helper process
  spawned by Quest (PowerShell process/credit probes, `tasklist`, `taskkill`,
  `reg`, the detached restart script) now uses `CREATE_NO_WINDOW`; the Python
  GUI helper uses the same flag. Merging an account and restarting WorkBuddy
  no longer flashes windows on screen.
- **Auto router now performs a full account merge on switch**: when the router
  rotates to another account (free-quota exhaustion, credit exhaustion, or the
  global paid → free fallback to another account) it closes the client and runs
  the same full merge as **Full Account Merge** — all sessions, Groups merged by
  name, Memory, Connectors and cloud channel mappings move to the target, with
  an automatic backup. The moved conversation still switches to the target
  model and auto-continues. If the merge fails, it falls back to the previous
  single-conversation handoff. `switch_to` history records `full_merge` and
  `merge` details.

#### WorkBuddy Quest 1.0.5 (2026-12-24)

- **Reliable WorkBuddy restart**: clicking **Restart WorkBuddy** (after merge,
  repair, session migration or rollback) now starts a detached relaunch helper
  *before* closing the client. The helper waits a few seconds for the old
  processes to release their locks, starts WorkBuddy from its own directory and
  removes itself. This fixes the case where the restart closed both WorkBuddy
  and WorkBuddy Quest and neither came back: if Quest was launched from inside
  WorkBuddy's kill-on-close job object, closing WorkBuddy also terminated Quest
  mid-restart, before it could launch the client again. The client is also
  never closed when its executable cannot be resolved, and launching falls back
  to the desktop shell (`explorer.exe`) when breaking out of the job object is
  not possible. The Python GUI restart path uses the same helper.

#### WorkBuddy Quest 1.0.4 (2026-12-24)

- **Merge same-name Groups during account merge**: when merging accounts, Groups
  with the same name (matched case-insensitively with collapsed whitespace) are
  now combined into one Group instead of creating two separate Groups. All
  conversations (`sessions.space_id`), automations (`automations.space_id`) and
  folder bindings (`space_folders`) are re-pointed to the surviving Group;
  metadata such as pinned state, folder paths and timestamps are merged, and
  the duplicate `spaces` rows are removed. A user-created Group is preferred as
  the survivor over auto-seeded ones, then the target account's own Group, then
  the one with the most conversations. Existing same-name duplicates inside the
  target account are consolidated as well.
- **Repair & merge Groups for existing duplicates**: `--repair-groups` (GUI /
  Rust **Repair & Merge Groups**) now also merges same-name Groups after
  adopting orphaned ones, and the new `--merge-groups` command (plus
  `migrate::merge_duplicate_groups` / `merge_duplicate_groups`) merges
  duplicate-name Groups on demand. Every group change writes a database backup
  first, so it can be restored with `--rollback`. `--diagnose` now reports
  duplicate-name Groups and the matching fix command.

#### WorkBuddy Quest 1.0.3 (2026-12-24)

- **Bidirectional free ↔ paid fallback with a 10-credit minimum**: added
  `min_credit_balance` (default 10; **Min credits** in both UIs, `--min-credit`
  in the CLI). Accounts whose live balance is known to be below the minimum are
  skipped as paid targets. When every account's free quota is exhausted, the
  router falls back to paid credits on the current account (if it holds at
  least the minimum) or rotates to a funded account on the paid model. When
  every account's balance is below the minimum, the router moves the
  conversation back to the same model's free quota on the current account (new
  `use_free` action / `using_free` state) or rotates to an account that still
  has free quota. Live zero/below-minimum balances now count as credit
  exhaustion in credit mode, stale exhaustion marks clear automatically when
  balances recover, and manual **Check Now** refreshes cached balances.
- **WorkBuddy 5.13+ saved-login discovery fix**: saved logins are now read from
  the relocated `~/.workbuddy/auth` and `~/.workbuddy-ai/auth` directories as
  well as the legacy `CodeBuddyExtension/Data/Public/auth` folder, and account
  switching writes to the directory the installed WorkBuddy build actually
  reads (new layout when active login, logout or `.migrated` markers are
  present, legacy directory otherwise). Fixes fresh installs showing only one
  saved login on machines updated to WorkBuddy 5.13+.
- **Paid-credit continuation and routing modes**: added per-account paid-credit
  fallback after free-quota exhaustion and explicit **Auto router on free
  quota** / **Auto router on credit** modes in the Python and Rust UIs, CLI
  (`--mode`, `--credit-uid`, `--clear-credit-uids`), router state and tests.
  Credit-exhaustion 429s are classified separately from free-quota 429s, the
  conversation model is switched in `sessions.model` with an audit event, and
  accounts with exhausted credits are skipped while marked.
- **Quest no longer closes with WorkBuddy**: process detection and executable
  discovery now ignore companion tools such as `workbuddy-quest.exe` (and the
  current process itself), so restarting, closing, or locating WorkBuddy does
  not terminate or launch WorkBuddy Quest by mistake.
- **Dynamic free-model discovery**: both Python and Rust UIs read the newest
  WorkBuddy product-config snapshot (`wb-product-config.json` /
  `acc-product-config-v3-*.json`) to build the free-model list and paid
  mappings instead of hard-coding it, honoring `allowPaidSwitch: false` and
  falling back to the built-in pairs only when no config exists. The live host
  now lists Hy4 flash, DeepSeek-V4.1-Flash and Kimi-K3.2-Flash (with its mapped
  paid models).
- **Automatic updates from GitHub Releases**: added `rust_app/src/update.rs`
  (version comparison, API + redirect lookup, x64 MSI/portable exe selection,
  SHA-256 verification, detached installer/relaunch helper), `--check-update`,
  `--update` and `--version` CLI flags, automatic checks on startup and every
  6 hours, Updates UI in the HUD/sidebar/About modal, `update_config.json`
  settings, and `.github/workflows/release.yml` to build and publish the static
  release, MSI, exe and `SHA256SUMS.txt`.
- **Usage analytics by project and speed**: the Usage Dashboard now groups
  tokens/credits/calls by project (`cwd`, falling back to transcript folder),
  shows per-model average output speed and TTFT from `agent.model_call.completed`
  client-log events over the last 30 days, and a Live Token Speed card refreshed
  every 2 seconds from the latest completed local call. Cache format bumped to
  v2 and includes log file signatures; tests and docs updated.

#### v1.6.4 (2026-12-11)

**New: automatic account routing**

- Watches the free-model daily quota (default `deepseek-v4.1-flash`, `credits: x0.00`) and switches to another saved account when it runs out
- Before switching, `handoff_session()` moves the active conversation (and its exclusive Group) to the target account with a per-session backup, so it can be continued after the restart
- Paid routes such as DeepSeek-SG are excluded; `model-rate-limit-cap` supports both nested-by-account and flat-by-scope layouts, and an optional `remaining` count is honoured when present
- Cooldown, daily switch cap, and dry-run mode
- New **🤖 Auto Account Router** GUI tab and `scripts/auto_router.py --status/--once/--watch`
- New `tests/test_auto_router.py`

#### v1.6.3 (2026-09-22)

**Fixed: the target account was resolved to the wrong uid — migration "succeeds" but the sidebar stays empty**

- `get_current_user_id()` now prefers **`account-snapshot.json` → `primary.uid`** (the client's real login, which is what the session list filters by). `storage.json`'s `genie.userId` drops to second priority, DB session count is the last resort
- Why: on the domestic edition those two sources can hold **two different uids** for a long time. The tool used to pick `storage.json`, so every run merged data into the account the UI never reads — the user retried 6 times and still saw an empty sidebar
- `--diagnose` now prints all four signals side by side (client login / storage.json / last daemon `listSessions` uid / per-account session counts) and states the `--target` conclusion explicitly
- `migrate()` gained a Phase 4.5 consistency check: when the target ≠ client login it lists the two recovery paths instead of just printing "done"
- Backup `meta.json` now records `source_uid`, `client_login_uid`, `storage_json_uid`, `session_counts` for post-mortems
- Fixed daemon-log parsing: nested JSON escapes its quotes (`\"userId\":\"...\"`), so the previous regex never matched
- **New: cloud channel mapping reset** — `edge-sync-mapping*.db` rows still point at the old account's channel, so EdgeSync believes the conversations are already synced and never re-uploads them; the migration now deletes only those rows (full DB backed up first, restored by `--rollback`, opt out with `--keep-cloud-mapping`)
- **New: `scripts/force-relogin.sh`** — moves `storage/skeleton/account-snapshot.json` aside to force a fresh login; its header documents the measured limitation (works, but the client may switch back after ~1 minute, so merging data is the durable fix)
- Interactive wizard now tags the client-login account with `← 客户端登录态（面板按它过滤）`
- `tests/run_tests.py` skips gracefully (exit 0) when the international edition is absent
- Docs: migration boundary list, two-login-sources section, tarball install fallback

#### v1.6.2 (2026-09-22)

**Fixed: sandbox-shim hijack crashing runs inside WorkBuddy sessions**

- When run from a WorkBuddy session's Bash, the injected `PYTHONPATH` points to a sandbox shim (sitecustomize.py) that hijacks `Path.mkdir`: even with `exist_ok=True`, an existing directory raises `PermissionError EEXIST`, crashing the migration at the backup phase (both the managed and the system Python are affected)
- The script now strips `PYTHONPATH` on startup and re-executes itself (equivalent to `env -u PYTHONPATH python3 migrate.py ...` without having to remember it); all `mkdir` call sites keep an `exists()` pre-check as a second line of defense

**Added: `--restart` to auto-restart the client after migration**

- `python3 migrate.py --source <UID> --yes --restart`: after migration/rollback, automatically quits and relaunches WorkBuddy (macOS) after a short delay, refreshing the session list immediately — no manual restart needed
- Implemented as a detached background job: the script prints its full output first, then triggers the restart; when invoked inside a WorkBuddy session, the current AI session will be interrupted (expected). Windows / Linux print a manual-restart reminder

#### v1.6.1 (2026-09-21)

**Fixed: `migrate_session.py` behavior/docs mismatches & silent failures** (all changes by [@bukall](https://github.com/bukall), PR #5)

- `--mode copy` across accounts no longer degrades to "reassign `user_id`": copy always keeps the source and clones one into the target account
- Sessions with an empty `cwd` no longer silently write the transcript into the `projects/` root (the client looks it up at `projects/<slug>/<id>.jsonl` — the migration would "succeed" but the conversation would never open). Now a three-level fallback (row `cwd` → session profile `cwd` → source transcript's directory name), and it aborts with a rollback hint if still undeterminable
- `--list` size stats now recurse into directories (previously `tool-results/` was under-counted as ~4KB)
- Top-level `sqlite3.Error` handler added: when a cross-edition insert hits a new NOT NULL column without default in the target DB, you get an actionable "rollback with --rollback" message instead of a traceback
- Soft-conflict overwrite: the deleted target conversation's `session_usage` rows are now backed up and rolled back too
- Client process detection no longer treats a failed check as "client is closed" (explicit `--force` required); non-Windows platforms additionally match `ps -eo args=` against full command lines, avoiding Electron bundle-name misses
- Transcript id rewriting now only touches `"sessionId":"..."` field values — a naive full-line replace used to corrupt message text that happened to contain the same id string (logs, paths)

**Fixed: data-safety & parsing issues in `migrate.py`**

- DB backup now uses the sqlite backup API (includes WAL data) instead of `shutil.copy2` on the main DB file — the latter captured a stale snapshot when the client was still running; falls back to file copy with an explicit warning
- `PRAGMA wal_checkpoint`'s busy flag is now checked: no more claiming "verification passed" when the checkpoint didn't complete
- Structured memory migration compares against **all** existing `memoryBlock`s in the target — repeated runs no longer append the same block twice
- `_get_storage_json_path()` respects `WORKBUDDY_MIGRATE_HOME` / `--dir` and no longer reads the real machine's platform storage.json; `STORAGE_JSON` being `None` no longer leads to a bare `open()`
- `get_connector_info()` reads `mcp.json` as UTF-8 explicitly (Chinese configs were silently swallowed, showing 0 servers)
- user_id detection now uses UUID-shape matching instead of "directory name contains a hyphen"
- `--rollback` accepts `--yes` to skip confirmation; combining it with `--source` etc. now errors out explicitly instead of silently prioritizing rollback

#### v1.6.0 (2026-09-10)

**Single-session cross-edition migration (domestic ⇄ international)** (this section's work by [@bukall](https://github.com/bukall), PR #5)

- **New**: `scripts/migrate_session.py` — migrate one conversation between editions
- **New**: carries `session_usage`, `workspaces` and the `projects/*.jsonl` transcript along (DB row alone = empty conversation)
- **New**: conflict prompts — hard conflict (same ID) offers 2 choices, soft conflict (same title, different ID) offers 3, both with a side-by-side diff and an overwrite recommendation
- **New**: `move` by default, `copy` optional; per-session backup, rollback touches nothing else
- **Improved**: current account now resolved from `storage/skeleton/account-snapshot.json` inside the data dir (edition-aware, cross-platform)
- **Safety**: refuses to run while a WorkBuddy client is running
- **Tests**: new `tests/` with fixture builder + 86 end-to-end checks, all in a temp dir

**Fixed: backup crashed when the transcript included a `tool-results/` directory**

- Large tool outputs spill to `projects/{slug}/{id}/tool-results/*.txt` — a **directory** named after the session.
  `shutil.copy2()` on it raised `PermissionError: [Errno 13]` on Windows and aborted the whole migration.
  Files and directories now go through a shared `copy_path()` / `remove_path()`.
- Same root cause affected migration copy, `move` source deletion, rollback restore and soft-conflict cleanup — all fixed.
- Size reporting now recurses into directories (previously `tool-results/` counted as 0).

**Fixed: same-edition `copy` said "nothing to migrate" and did nothing**

- `_migrate_intra` only implemented the "reassign `user_id`" case; when the session already belonged to the current account there was nothing to reassign, so it bailed out.
- It now clones: new session id, title suffixed with 「（副本）」, transcript and task data copied.
- The clone rewrites every in-transcript `"sessionId"` and renames the transcript / `tool-results/` to the new id.
- Rollback handles `kind=session_clone` separately — it removes only the copy, never the original.
- A failed backup now cleans itself up instead of leaving a half-written directory.

**Changes to the existing `migrate.py`:**

- Current account detection now uses `storage/skeleton/account-snapshot.json` (edition-aware, cross-platform — by [@fhjowe](https://github.com/fhjowe), PR #6)
- Rollback safety: if `meta.json` is missing and `target_uid` is empty, Memory/Connectors restore is skipped — the path would otherwise degrade to the whole `connectors/` dir and `rmtree` **every account's config**
- Rollback completeness: Connectors/Memory are restored whenever the backup has them, even if the target no longer exists
- Memory migration creates `memory/` when missing instead of crashing

#### v1.5.0 (2026-09-09)

**Domestic / International edition support**

- **New**: support for WorkBuddy International edition (data directory `~/.workbuddy-ai/`) via `--intl` flag or interactive wizard selection
- **Improved**: interactive wizard now prompts for edition choice with path details
- **Default**: without any flag, the data directory is auto-detected (non-empty `~/.workbuddy-ai` wins); `--intl` / `--dir` pin it explicitly

#### v1.4.0 (2026-08-06)

**Cross-platform support + current-account detection fix** (thanks [@yuren238](https://github.com/yuren238), PR #1)

- **Cross-platform**: storage.json path auto-adapts to macOS / Windows / Linux (no more hardcoded macOS path)
- **Bug fix**: current account is now detected from storage.json as the authoritative source, with the DB's most-frequent user_id as a cross-check. Previously the "latest session" heuristic could misidentify a stale old account as the current one
- **New**: `--target` flag to explicitly set the target account without switching logins
- **Improved**: interactive wizard now asks for target and source accounts explicitly, avoiding auto-inference errors
- **Bug fix**: emoji output no longer crashes on Windows GBK/CP936 terminals (UnicodeEncodeError)

#### v1.3.0 (2026-05-26)

**Critical fix: Migration was silently skipped due to stale user_id**

- **Bug fix**: `get_current_user_id()` now uses multi-source cross-validation — reads from both DB latest session and `storage.json`, warns when inconsistent, prioritizes DB value. Previously relied solely on `genie.userId` which could be stale after account switch, causing `source == target` and migration being skipped.
- **Bug fix**: `migrate_sessions()` now performs WAL checkpoint after UPDATE (not just before), and verifies source user_id is zero. Previously, modifications could be lost on client restart due to unflushed WAL logs.
- **SKILL.md**: Added AI manual migration best practices, 3 new troubleshooting entries.
- **README**: Updated feature list, workflow description, and version badge.

#### v1.2.0 (2026-05-25)

- Added task history recovery (`--list-tasks`, `--restore-tasks`)
- Added interactive wizard mode
- Added `--generate-commands` for TaskCreate tool

#### v1.1.0 (2026-05-25)

- Initial public release
- Session, Memory, Connector migration
- Auto-backup + rollback support

### License

[MIT](LICENSE) © 2026
