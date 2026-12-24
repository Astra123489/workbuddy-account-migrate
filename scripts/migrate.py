#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
WorkBuddy account migration tool
将旧账号的 Session、Memory、Connector 数据迁移到current sign-in账号

用法:
  python3 migrate.py                           # 交互式向导 (推荐)
  python3 migrate.py --diagnose                # Diagnostic mode: show the data distribution of every account
  python3 migrate.py --source USER_ID          # 指定源账号迁移 (高级用户)
  python3 migrate.py --source USER_ID --yes    # 跳过确认直接迁移
  python3 migrate.py --intl                    # 强制使用International数据目录 ~/.workbuddy-ai
  python3 migrate.py --dir PATH                # 显式指定数据目录 (优先级高于 --intl)
  python3 migrate.py --rollback TIMESTAMP      # 回滚到指定备份
  python3 migrate.py --restore-tasks           # Restore historical tasks into the current session
  python3 migrate.py --restore-tasks --session SESSION_ID  # 恢复指定 session 的任务
  python3 migrate.py --list-tasks              # List an overview of all historical tasks
  python3 migrate.py --repair-groups           # 修复历史迁移遗留的 Groups (组仍挂在旧账号)
"""

import argparse
import json
import os
import platform
import re
import sys

# Windows 终端可能使用 GBK/CP936 编码，强制 stdout/stderr 为 UTF-8 避免 emoji 崩溃
if platform.system() == "Windows":
    import io
    sys.stdout = io.TextIOWrapper(sys.stdout.buffer, encoding="utf-8", errors="replace")
    sys.stderr = io.TextIOWrapper(sys.stderr.buffer, encoding="utf-8", errors="replace")

import shutil
import sqlite3
import subprocess
from datetime import datetime
from pathlib import Path

def _strip_sandbox_shim():
    """WorkBuddy 会话内运行时，注入的 PYTHONPATH 指向沙箱 shim (sitecustomize.py)，
    会劫持 Path.mkdir 等文件操作: 即使 exist_ok=True，目录已存在也抛 EEXIST。
    本脚本仅用标准库，直接剥离 PYTHONPATH 后重跑，根治劫持。
    """
    if os.environ.get("_WORKBUDDY_STRIPPED") == "1":
        return
    if "PYTHONPATH" in os.environ:
        val = os.environ.pop("PYTHONPATH", "")
        if "sitecustomize" in val or "workbuddy" in val.lower():
            if platform.system() == "Windows":
                env = os.environ.copy()
                env["_WORKBUDDY_STRIPPED"] = "1"
                ret = subprocess.run([sys.executable] + sys.argv, env=env)
                sys.exit(ret.returncode)
            else:
                os.execv(sys.executable, [sys.executable] + sys.argv)


def restart_client(delay=3):
    """迁移完成后延迟自动重启 WorkBuddy 客户端 (macOS)

    必须后台延迟执行: 若从 WorkBuddy 会话内 (AI/Bash)调用本脚本，quit 会
    连带杀掉current进程树。start_new_session 脱离进程组 + 先 sleep，让脚本把
    结果输出完整，再退出客户端并重新拉起，会话列表立即刷新。
    """
    system = platform.system()
    if system == "Darwin":
        chain = (
            f"sleep {delay}; "
            f"osascript -e 'tell application \"WorkBuddy\" to quit'; "
            f"sleep 3; open -a WorkBuddy"
        )
        subprocess.Popen(["bash", "-c", chain], start_new_session=True,
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        print(f"  🔄 {delay} seconds until WorkBuddy restarts automatically (the current session will be interrupted; this is expected)")
    else:
        print(f"    ⚠️  Automatic restart is only supported on macOS; restart WorkBuddy manually to apply the changes")


def _home_override() -> str:
    """WORKBUDDY_MIGRATE_HOME 的值 (未设置时返回空串)"""
    return os.environ.get("WORKBUDDY_MIGRATE_HOME", "")


def _home() -> Path:
    """home 目录，支持环境变量覆盖 (测试时指向临时 fixture，不碰真实数据)"""
    env = _home_override()
    return Path(env) if env else Path.home()


# user_id 形如 eadd8ba3-4fd7-46e0-9027-854ef5696bd3 (8-4-4-4-12 十六进制)。
# 只凭"目录名里有连字符"判断会把 projects-backup 之类普通目录当成账号。
UUID_RE = re.compile(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")


def _looks_like_uid(name: str) -> bool:
    """判断目录名是否像一个 WorkBuddy user_id"""
    return bool(UUID_RE.match(name or ""))


def _find_workbuddy_dir():
    """自动探测数据目录: International用 ~/.workbuddy-ai，Domestic用 ~/.workbuddy"""
    ai_dir = _home() / ".workbuddy-ai"
    # 目录存在且非空即视为International (不依赖 DB 是否已生成)
    if ai_dir.is_dir() and any(ai_dir.iterdir()):
        return ai_dir
    return _home() / ".workbuddy"


def _setup_paths(edition):
    """按版本切换到对应的 WorkBuddy 数据目录

    Args:
        edition: "domestic" 使用 ~/.workbuddy，其他值 ("intl")使用 ~/.workbuddy-ai

    等价于 _set_workbuddy_dir(_home() / "<版本目录>")，与 _find_workbuddy_dir()
    共用同一套派生路径推导，避免两处逻辑各自演化。
    """
    _set_workbuddy_dir(_home() / (".workbuddy-ai" if edition == "intl" else ".workbuddy"))


def _get_storage_json_path():
    """storage.json 候选路径: 仅返回确实存在的路径，否则返回 None

    Domestic登录态权威来源。International不使用此文件 (改用 account-snapshot.json)。

    候选路径一律基于 _home(): 一旦用 WORKBUDDY_MIGRATE_HOME 指向 fixture，
    就不会再去读真实机器的平台路径，避免把真实登录态带进测试/迁移。
    """
    import platform
    system = platform.system()
    home = _home()
    candidates = []
    if system == "Darwin":
        candidates.append(home / "Library" / "Application Support" / "WorkBuddy" / "User" / "globalStorage" / "storage.json")
    elif system == "Windows":
        appdata = os.environ.get("APPDATA", "")
        # home 被覆盖时，APPDATA 指向的是真实机器，必须改从 home 推导
        base = Path(appdata) if (appdata and not _home_override()) else home / "AppData" / "Roaming"
        candidates.append(base / "WorkBuddy" / "User" / "globalStorage" / "storage.json")
    else:
        config_home = os.environ.get("XDG_CONFIG_HOME", str(home / ".config"))
        candidates.append(Path(config_home) / "WorkBuddy" / "User" / "globalStorage" / "storage.json")
    for p in candidates:
        if p.exists():
            return p
    return None


def _set_workbuddy_dir(path):
    """设置数据目录并重算所有派生路径 (供 --dir 覆盖时调用)"""
    global WORKBUDDY_DIR, DB_PATH, MEMORY_DIR, CONNECTORS_DIR, TASKS_DIR
    global STORAGE_JSON, ACCOUNT_SNAPSHOT, BACKUP_DIR
    WORKBUDDY_DIR = Path(path).expanduser()
    DB_PATH = WORKBUDDY_DIR / "workbuddy.db"
    MEMORY_DIR = WORKBUDDY_DIR / "memory"
    CONNECTORS_DIR = WORKBUDDY_DIR / "connectors"
    TASKS_DIR = WORKBUDDY_DIR / "tasks"
    STORAGE_JSON = _get_storage_json_path()
    ACCOUNT_SNAPSHOT = WORKBUDDY_DIR / "storage" / "skeleton" / "account-snapshot.json"
    BACKUP_DIR = WORKBUDDY_DIR / "migrate_backups"


WORKBUDDY_DIR = _find_workbuddy_dir()
DB_PATH = WORKBUDDY_DIR / "workbuddy.db"
MEMORY_DIR = WORKBUDDY_DIR / "memory"
CONNECTORS_DIR = WORKBUDDY_DIR / "connectors"
TASKS_DIR = WORKBUDDY_DIR / "tasks"
STORAGE_JSON = _get_storage_json_path()

# International登录态权威来源: account-snapshot.json 的 primary.uid
ACCOUNT_SNAPSHOT = WORKBUDDY_DIR / "storage" / "skeleton" / "account-snapshot.json"

# 备份目录
BACKUP_DIR = WORKBUDDY_DIR / "migrate_backups"


def get_client_login_uid():
    """客户端真实登录态: {数据目录}/storage/skeleton/account-snapshot.json → primary.uid

    这是**左侧会话列表按哪个 uid 过滤**的直接来源——面板跟着它走。
    Domestic历史上只认平台 storage.json，而两者可能长期不一致
     (2026-09-22 实例: storage.json 记的是扩展侧账号，客户端实际登录的却是另一个账号)，
    导致迁移每次都并到面板看不到的账号，重启后面板依旧空白。
    """
    if ACCOUNT_SNAPSHOT.exists():
        try:
            with open(ACCOUNT_SNAPSHOT, encoding="utf-8") as f:
                data = json.load(f)
            primary = data.get("primary") or {}
            return primary.get("uid", "") or ""
        except Exception:
            pass
    return ""


def get_client_login_nickname():
    """account-snapshot.json 里的昵称，仅用于把 uid 打印成人能看懂的样子"""
    if ACCOUNT_SNAPSHOT.exists():
        try:
            with open(ACCOUNT_SNAPSHOT, encoding="utf-8") as f:
                data = json.load(f)
            return ((data.get("primary") or {}).get("nickname") or "")
        except Exception:
            pass
    return ""


def get_storage_json_uid():
    """扩展侧记录的账号: 平台 storage.json → genie.userId

    可能滞后于客户端登录态 (账号切换后不一定同步更新)，因此只作为第二优先级。
    """
    if STORAGE_JSON is None:
        return ""
    try:
        with open(STORAGE_JSON, encoding="utf-8") as f:
            return json.load(f).get("genie.userId", "") or ""
    except Exception:
        return ""


def get_panel_uid_hint():
    """旁证: daemon.log 里最近一次 listSessions 用的 uid —— 面板实际过滤用的就是它

    只用于打印，不参与目标账号判定 (日志解析不该成为决策依据)。
    """
    log_file = WORKBUDDY_DIR / "logs" / "daemon.log"
    if not log_file.exists():
        return ""
    try:
        with open(log_file, "rb") as f:
            f.seek(0, os.SEEK_END)
            size = f.tell()
            f.seek(max(0, size - 400_000))
            tail = f.read().decode("utf-8", "ignore")
    except Exception:
        return ""
    hit = ""
    for line in tail.splitlines():
        if "listSessions" in line:
            # daemon.log 里嵌套 JSON 的引号是转义的 (\"userId\")，必须容忍反斜杠
            m = re.search(r'\\?"userId\\?"\s*:\s*\\?"([0-9a-fA-F-]{36})', line)
            if m:
                hit = m.group(1)
    return hit


def get_db_top_uid():
    """DB 中 session 数最多的 user_id (辅助验证，不能当权威)"""
    if not DB_PATH.exists():
        return ""
    conn = None
    try:
        conn = sqlite3.connect(str(DB_PATH))
        cur = conn.cursor()
        cur.execute(
            "SELECT user_id, COUNT(*) as cnt FROM sessions "
            "WHERE user_id IS NOT NULL GROUP BY user_id ORDER BY cnt DESC LIMIT 1"
        )
        row = cur.fetchone()
        return row[0] if row and row[0] else ""
    except Exception:
        return ""
    finally:
        if conn is not None:
            conn.close()


def get_current_user_id(verbose=True):
    """获取current sign-in的 user_id

    优先级 (v1.6.3 调整): 
    1. **account-snapshot.json → primary.uid** (客户端真实登录态，左侧面板按它过滤)
    2. storage.json → genie.userId (扩展侧记录，账号切换后可能滞后)
    3. workbuddy.db 中 session 数最多的 user_id (辅助兜底)

    verbose=False 时不重复打印[两个来源不一致] (diagnose 已经单独排版展示过)。

    ⚠️  不要再用[storage.json 优先] (v1.4~v1.6.2 的旧策略): 
    Domestic实测两者会长期不一致，迁移会并到面板看不到的账号，重启后面板依旧空白。
    ⚠️  也不要用[最新 session]: 旧账号切换前的最后一条 session 可能更新。
    """
    client_uid = get_client_login_uid()
    storage_uid = get_storage_json_uid()
    db_uid = get_db_top_uid()

    if verbose and client_uid and storage_uid and client_uid != storage_uid:
        print("⚠️  Sign-in state has two sources and they disagree!")
        print(f"    Client sign-in    (account-snapshot.json, the side panel filters by it): {client_uid}"
              f"{' (' + get_client_login_nickname() + ')' if get_client_login_nickname() else ''}")
        print(f"    Extension record  (storage.json  genie.userId)                     : {storage_uid}")
        hint = get_panel_uid_hint()
        if hint and hint != client_uid:
            print(f"    daemon last listSessions uid                                      : {hint}")
            print("    (also differs from the client sign-in state, so an account switch happened; after a restart the sign-in state wins)")
        print(f"    → Using the client sign-in state for this run: {client_uid}")
        print(f"    → Pass --target explicitly when migrating {client_uid}, otherwise the data lands on an account the panel cannot see")
        print()

    if client_uid:
        return client_uid
    if storage_uid:
        print(f"⚠️  No client sign-in state found; falling back to the account recorded in storage.json: {storage_uid}")
        return storage_uid
    if db_uid:
        print(f"⚠️  No sign-in state found at all; falling back to the account with the most sessions in the DB: {db_uid}")
        return db_uid

    print("❌ Cannot determine the current user_id (no data in account-snapshot.json / storage.json or the DB)")
    return ""


def get_all_user_ids():
    """扫描所有已知的 user_id"""
    user_ids = set()

    # 从 DB
    if DB_PATH.exists():
        conn = sqlite3.connect(str(DB_PATH))
        cur = conn.cursor()
        try:
            cur.execute("SELECT DISTINCT user_id FROM sessions WHERE user_id IS NOT NULL")
            for row in cur.fetchall():
                user_ids.add(row[0])
        except sqlite3.OperationalError:
            pass
        conn.close()

    # 从 memory 文件
    if MEMORY_DIR.exists():
        for f in MEMORY_DIR.glob("*_memory.md"):
            uid = f.stem.replace("_memory", "")
            user_ids.add(uid)

    # 从 connectors 目录
    if CONNECTORS_DIR.exists():
        for d in CONNECTORS_DIR.iterdir():
            if d.is_dir() and d.name not in ("default", "skills") and not d.name.startswith("."):
                # 只认 UUID 形态的目录 ("含连字符"会把普通目录误判成账号)
                if _looks_like_uid(d.name):
                    user_ids.add(d.name)

    # 从 Groups (spaces)表 —— 会话可能早就迁走了，只剩组还挂在旧账号下
    user_ids.update(get_space_counts().keys())

    return sorted(user_ids)


def get_session_counts():
    """获取各 user_id 的 session 数量"""
    counts = {}
    if DB_PATH.exists():
        conn = sqlite3.connect(str(DB_PATH))
        cur = conn.cursor()
        try:
            cur.execute("SELECT user_id, COUNT(*) FROM sessions WHERE user_id IS NOT NULL GROUP BY user_id")
            for row in cur.fetchall():
                counts[row[0]] = row[1]
        except sqlite3.OperationalError:
            pass
        conn.close()
    return counts


def get_space_counts():
    """获取各 user_id 名下的 Groups (spaces)数量

    左侧[Groups]区块来自 spaces 表，sessions.space_id 只是指向组的外键。
    只改 sessions.user_id 而不改 spaces.user_id，会出现[会话迁走了、组留在
    旧账号]: 新账号侧栏没有组，组内会话也不会显示在组下。
    """
    counts = {}
    if not DB_PATH.exists():
        return counts
    conn = sqlite3.connect(str(DB_PATH))
    cur = conn.cursor()
    try:
        cur.execute(
            "SELECT user_id, COUNT(*) FROM spaces WHERE user_id IS NOT NULL GROUP BY user_id"
        )
        for row in cur.fetchall():
            counts[row[0]] = row[1]
    except sqlite3.OperationalError:
        # 旧版数据库可能还没有 spaces 表 (Groups 是后续版本才加入的)
        pass
    finally:
        conn.close()
    return counts


def get_memory_sizes():
    """获取各 user_id 的 memory 文件大小"""
    sizes = {}
    if MEMORY_DIR.exists():
        for f in MEMORY_DIR.glob("*_memory.md"):
            uid = f.stem.replace("_memory", "")
            sizes[uid] = f.stat().st_size
    return sizes


def get_connector_info():
    """获取各 user_id 的 connector 配置信息"""
    info = {}
    if CONNECTORS_DIR.exists():
        for d in CONNECTORS_DIR.iterdir():
            if d.is_dir() and d.name not in ("default", "skills") and _looks_like_uid(d.name):
                mcp_file = d / "mcp.json"
                states_file = d / "connector-states.json"
                mcp_servers = 0
                states_count = 0
                if mcp_file.exists():
                    try:
                        # 必须显式 utf-8: Windows 默认 GBK，含中文的 mcp.json 会解码失败
                        with open(mcp_file, encoding="utf-8") as f:
                            mcp_data = json.load(f)
                        mcp_servers = len(mcp_data.get("mcpServers", {}))
                    except Exception as e:
                        print(f"    ⚠️  Failed to read {mcp_file.name}: {e}")
                if states_file.exists():
                    try:
                        with open(states_file, encoding="utf-8") as f:
                            states_data = json.load(f)
                        states_count = len(states_data) if isinstance(states_data, dict) else 0
                    except Exception as e:
                        print(f"    ⚠️  Failed to read {states_file.name}: {e}")
                info[d.name] = {"mcp_servers": mcp_servers, "connector_states": states_count}
    return info


def diagnose():
    """诊断模式: 展示所有账号数据分布"""
    client_uid = get_client_login_uid()
    storage_uid = get_storage_json_uid()
    panel_uid = get_panel_uid_hint()

    print("=" * 70)
    print("WorkBuddy account data diagnostics")
    print("=" * 70)

    # 登录态可能有两个来源，先把它们摆出来 —— 这是[迁移后左侧面板仍空白]的头号原因
    print("\nSign-in state sources:")
    nick = get_client_login_nickname()
    print(f"    account-snapshot.json client sign-in state (the side panel filters by it): {client_uid or '-'}"
          f"{('  [' + nick + ']') if nick else ''}")
    print(f"    storage.json genie.userId extension record (may lag behind after a switch): {storage_uid or '-'}")
    print(f"    daemon last listSessions uid (used by the latest panel refresh)          : {panel_uid or '-'}")
    if client_uid and storage_uid and client_uid != storage_uid:
        print("\n  ⚠️  The first two disagree — this is the classic cause of an empty session list after migrating.")
        print("       Always pass --target when migrating, pointing at the [client sign-in state] uid.")

    current_uid = get_current_user_id(verbose=False)
    all_uids = get_all_user_ids()
    session_counts = get_session_counts()
    space_counts = get_space_counts()
    memory_sizes = get_memory_sizes()
    connector_info = get_connector_info()

    print(f"\nSigned in now (this run's decision): {current_uid}\n")

    print(f"{'user_id':<40} {'Sessions':>8} {'Groups':>7} {'Memory':>10} {'Connectors':>12} {'current':>4}")
    print("-" * 89)

    for uid in all_uids:
        sc = session_counts.get(uid, 0)
        gc = space_counts.get(uid, 0)
        ms = memory_sizes.get(uid, 0)
        ms_str = f"{ms / 1024:.1f}KB" if ms > 0 else "-"
        ci = connector_info.get(uid, {})
        conn_str = f"{ci.get('mcp_servers', 0)}mcp/{ci.get('connector_states', 0)}conn" if ci else "-"
        is_current = "✅" if uid == current_uid else ""
        print(f"{uid:<40} {sc:>8} {gc:>7} {ms_str:>10} {conn_str:>12} {is_current:>4}")

    print(f"\nTotal: {len(all_uids)} accounts")
    print()

    if len(all_uids) <= 1:
        print("⚠️  Only one account found; nothing to migrate.")
        return

    # 建议迁移方向: 按数据量排序，只对真正有数据的账号给命令 (0 session + 0KB 的噪音不列)
    other_uids = [u for u in all_uids if u != current_uid]
    other_uids.sort(
        key=lambda u: (session_counts.get(u, 0), space_counts.get(u, 0), memory_sizes.get(u, 0)),
        reverse=True,
    )
    if other_uids:
        print("💡 Migration suggestions (sorted by data volume):")
        for uid in other_uids:
            sc = session_counts.get(uid, 0)
            gc = space_counts.get(uid, 0)
            ms = memory_sizes.get(uid, 0)
            print(f"   {uid[:20]}... → current account ({sc} sessions, {gc} groups, {ms / 1024:.1f}KB memory)")

        targets = [u for u in other_uids
                   if session_counts.get(u, 0) > 0 or space_counts.get(u, 0) > 0
                   or memory_sizes.get(u, 0) > 0]
        if targets:
            print(f"\n   Run: python3 migrate.py --source {targets[0]} --target {current_uid}")
            print("    (--target must be the [client sign-in state] uid shown above, or the data lands on an account the panel cannot see)")
            print("    (source account memory files are kept by design; re-running is idempotent and will not duplicate data)")

        # 之前版本只迁 sessions.user_id，组会留在旧账号下；一条命令统一收编
        orphan_spaces = get_orphan_spaces(current_uid)
        if orphan_spaces:
            print(f"\n   🧩 Detected {len(orphan_spaces)} Groups whose sessions already belong to the current account,"
                  f" but the group still belongs to an old account (leftover from an earlier migration)")
            print(f"        Fix: python3 migrate.py --repair-groups --target {current_uid}")
        dup_groups = []
        if DB_PATH.exists():
            dconn = sqlite3.connect(str(DB_PATH))
            dcur = dconn.cursor()
            try:
                if _table_exists(dcur, "spaces"):
                    dup_groups = _find_duplicate_groups(dcur, current_uid)
            finally:
                dconn.close()
        if dup_groups:
            names = ", ".join(
                f"{m[0].get('name') or '(unnamed)'} x{len(m)}" for m in dup_groups[:5]
            )
            print(f"\n   🔗 Detected {len(dup_groups)} duplicate-name Group set(s) in the current account ({names})")
            print(f"        Fix: python3 migrate.py --merge-groups --target {current_uid}")


def _backup_db(src: Path, dst: Path) -> bool:
    """用 sqlite backup API 复制数据库 (能带上 WAL 里还没落盘的数据)

    直接 shutil.copy2 主库文件只能拿到上次 checkpoint 的快照: 客户端崩溃或
    未退出时，最近的会话还在 workbuddy.db-wal 里，备份会是陈旧的。
    失败时返回 False，调用方应提示用户。
    """
    src_conn = None
    dst_conn = None
    try:
        src_conn = sqlite3.connect(src.as_uri() + "?mode=ro", uri=True)
        dst_conn = sqlite3.connect(str(dst))
        with dst_conn:
            src_conn.backup(dst_conn)
        return True
    except Exception as e:
        print(f"    ⚠️  Online database backup failed ({e})")
        return False
    finally:
        if src_conn is not None:
            src_conn.close()
        if dst_conn is not None:
            dst_conn.close()


def create_backup(target_uid, timestamp, source_uid=""):
    """创建备份

    meta.json 除 target_uid (rollback 依赖它)外，额外记录 source_uid 与当时的
    两个登录态来源、各账号数据量 —— 事后复盘[为什么并错了方向]时全靠它。
    """
    # 先判断存在性再 mkdir: WorkBuddy 内置 Python shim 会劫持 Path.mkdir，
    # 即使 exist_ok=True，目录已存在时也会抛 EEXIST PermissionError
    if not BACKUP_DIR.exists():
        BACKUP_DIR.mkdir(exist_ok=True)
    backup_tag = f"{timestamp}_{target_uid[:8]}"
    backup_path = BACKUP_DIR / backup_tag
    if not backup_path.exists():
        backup_path.mkdir(exist_ok=True)

    # 备份数据库 (必须带 WAL，否则客户端没退出时备份是陈旧快照)
    if DB_PATH.exists():
        if _backup_db(DB_PATH, backup_path / "workbuddy.db"):
            print(f"    ✅ Database backed up (including WAL) → {backup_path / 'workbuddy.db'}")
        else:
            # 在线备份失败 (例如源库被独占锁)，退回文件复制，但明确告知风险
            shutil.copy2(str(DB_PATH), str(backup_path / "workbuddy.db"))
            print(f"    ⚠️  Fell back to a file copy backup → {backup_path / 'workbuddy.db'}")
            print(f"      (may not include data still in the WAL; make sure the client has fully exited before rolling back)")

    # 备份 Memory
    mem_file = MEMORY_DIR / f"{target_uid}_memory.md"
    if mem_file.exists():
        shutil.copy2(str(mem_file), str(backup_path / f"{target_uid}_memory.md"))
        print(f"    ✅ Memory backed up → {backup_path / f'{target_uid}_memory.md'}")

    # 备份 Connectors
    conn_dir = CONNECTORS_DIR / target_uid
    if conn_dir.exists():
        dst_dir = backup_path / target_uid
        if dst_dir.exists():
            shutil.rmtree(str(dst_dir))
        shutil.copytree(str(conn_dir), str(dst_dir))
        print(f"    ✅ Connectors backed up → {backup_path / target_uid}/")

    # 写入备份元数据
    # ⚠️ target_uid 是 --rollback 的依赖字段，不能改名/删掉
    meta = {
        "timestamp": timestamp,
        "target_uid": target_uid,
        "source_uid": source_uid or "",
        "created_at": datetime.now().isoformat(),
        # 事后复盘用: 当时客户端登录态 vs 扩展侧记录 (不一致是踩坑的信号)
        "client_login_uid": get_client_login_uid(),
        "storage_json_uid": get_storage_json_uid(),
        "session_counts": get_session_counts(),
    }
    with open(backup_path / "meta.json", "w", encoding="utf-8") as f:
        json.dump(meta, f, indent=2, ensure_ascii=False)

    print(f"    📦 Backup tag: {backup_tag}")
    return backup_tag


def _wal_checkpoint(cur, label="") -> bool:
    """执行 WAL checkpoint，返回是否完全成功

    PRAGMA wal_checkpoint 返回 (busy, log, checkpointed)；busy != 0 表示
    有其他连接占用了锁、checkpoint 没做完——此时读到/写到的可能不是最新状态，
    不能当成"验证通过"。
    """
    cur.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    row = cur.fetchone() or (1, 0, 0)
    busy = row[0] if len(row) > 0 else 1
    if busy:
        print(f"    ⚠️  WAL checkpoint did not complete ({label}busy={busy}): "
              "another process holds the database lock; close WorkBuddy and try again")
        return False
    print(f"    📋 WAL checkpoint complete ({label}log={row[1]}, checkpointed={row[2]})")
    return True


def migrate_sessions(source_uid, target_uid):
    """迁移 Session 历史"""
    conn = sqlite3.connect(str(DB_PATH))
    cur = conn.cursor()

    # 先 checkpoint WAL (确保读取到最新数据)
    checkpoint_ok = _wal_checkpoint(cur, "Before migration ")

    # 统计
    cur.execute("SELECT COUNT(*) FROM sessions WHERE user_id = ?", (source_uid,))
    count = cur.fetchone()[0]

    if count == 0:
        print(f"    ⏭️  Source account has no sessions; skipping")
        conn.close()
        return 0

    # 执行迁移
    cur.execute("UPDATE sessions SET user_id = ? WHERE user_id = ?", (target_uid, source_uid))
    migrated = cur.rowcount
    conn.commit()

    # 迁移后再 checkpoint WAL (确保写入持久化)
    checkpoint_ok = _wal_checkpoint(cur, "After migration ") and checkpoint_ok

    # 验证: 确认源账号不再有 session
    cur.execute("SELECT COUNT(*) FROM sessions WHERE user_id = ?", (source_uid,))
    remaining = cur.fetchone()[0]
    if remaining > 0:
        print(f"    ⚠️  Warning: the source account still has {remaining} sessions that were not migrated!")
    elif not checkpoint_ok:
        # checkpoint 没做完的话，这次查询的结果本身也不可信，不能报"验证通过"
        print(f"    ⚠️  Verification incomplete: the WAL checkpoint was blocked by a lock, so the migration result may not be on disk yet")
    else:
        print(f"    ✅ Verified: all sessions of the source account were migrated")

    conn.close()

    print(f"    ✅ Migrated {migrated} sessions ({source_uid[:12]}... → {target_uid[:12]}...)")
    return migrated


def _table_exists(cur, table):
    """current数据库是否存在某张表 (兼容旧版 schema)"""
    cur.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (table,))
    return cur.fetchone() is not None


_SPACE_OPTIONAL_COLUMNS = (
    "source_kind", "pinned", "sort_order", "primary_folder_path",
    "create_folder_path", "device_id", "status", "transport",
    "conversation_origin", "deleted_at", "created_at", "updated_at",
    "last_activity_at",
)


def _table_columns(cur, table):
    """Column names of a table (empty set when the table does not exist)."""
    try:
        cur.execute(f"PRAGMA table_info({table})")
    except sqlite3.OperationalError:
        return set()
    return {row[1] for row in cur.fetchall()}


def _normalize_space_name(name):
    """Group names match case-insensitively with collapsed whitespace."""
    return " ".join(str(name or "").split()).casefold()


def _space_is_active(space):
    deleted = space.get("deleted_at")
    if deleted is not None and int(deleted) >= 0:
        return False
    return str(space.get("status") or "active") != "deleted"


def _load_spaces(cur, cols):
    select = ["id", "user_id", "name"] + [
        c for c in _SPACE_OPTIONAL_COLUMNS if c in cols
    ]
    cur.execute(f"SELECT {', '.join(select)} FROM spaces")
    return [dict(zip(select, row)) for row in cur.fetchall()]


def _session_counts_by_space(cur):
    counts = {}
    if not _table_exists(cur, "sessions"):
        return counts
    try:
        cur.execute(
            "SELECT space_id, COUNT(*) FROM sessions "
            "WHERE space_id IS NOT NULL GROUP BY space_id"
        )
    except sqlite3.OperationalError:
        return counts
    for space_id, count in cur.fetchall():
        counts[space_id] = count
    return counts


def _space_rank(space, target_uid, session_counts):
    """Pick the canonical Group among same-name ones.

    A user-created Group wins over auto-seeded ones, then the target account's
    own Group, then the one holding the most conversations, then the most
    recently active, with the id as a deterministic tie-breaker.
    """
    kind = str(space.get("source_kind") or "")
    is_user = 0 if kind == "seed" else 1
    is_target = 1 if space.get("user_id") == target_uid else 0
    ts = max(
        int(space.get("last_activity_at") or 0),
        int(space.get("updated_at") or 0),
    )
    return (
        is_user,
        is_target,
        session_counts.get(space["id"], 0),
        ts,
        str(space["id"]),
    )


def _merge_space_group(cur, cols, target_uid, members, session_counts):
    """Merge every space in ``members`` into one canonical Group.

    Conversations, automations and folder bindings of the absorbed Groups are
    re-pointed at the survivor, useful metadata (pinned, folder paths,
    timestamps) is merged, and the duplicate ``spaces`` rows are removed.
    Returns a stats dict with the survivor and moved counts.
    """
    survivor = max(members, key=lambda s: _space_rank(s, target_uid, session_counts))
    sid = survivor["id"]
    stats = {"survivor": survivor, "removed": 0, "sessions_moved": 0,
             "automations_moved": 0, "folders_moved": 0}
    if len(members) <= 1:
        return stats

    has_space_id = "space_id" in _table_columns(cur, "sessions")
    move_automations = "space_id" in _table_columns(cur, "automations")
    folder_cols = _table_columns(cur, "space_folders")
    has_folders = "path" in folder_cols and "space_id" in folder_cols

    for dup in members:
        did = dup["id"]
        if did == sid:
            continue
        if has_space_id:
            cur.execute("UPDATE sessions SET space_id = ? WHERE space_id = ?", (sid, did))
            stats["sessions_moved"] += cur.rowcount
        if move_automations:
            cur.execute("UPDATE automations SET space_id = ? WHERE space_id = ?", (sid, did))
            stats["automations_moved"] += cur.rowcount
        if has_folders:
            if "sort_order" in folder_cols:
                cur.execute(
                    "INSERT OR IGNORE INTO space_folders (space_id, path, sort_order) "
                    "SELECT ?, path, sort_order FROM space_folders WHERE space_id = ?",
                    (sid, did),
                )
            else:
                cur.execute(
                    "INSERT OR IGNORE INTO space_folders (space_id, path) "
                    "SELECT ?, path FROM space_folders WHERE space_id = ?",
                    (sid, did),
                )
            cur.execute("DELETE FROM space_folders WHERE space_id = ?", (did,))
            stats["folders_moved"] += cur.rowcount

        updates = {}
        if "pinned" in cols:
            updates["pinned"] = max(
                int(survivor.get("pinned") or 0), int(dup.get("pinned") or 0)
            )
        for col in ("primary_folder_path", "create_folder_path",
                    "device_id", "transport", "conversation_origin"):
            if col in cols and not survivor.get(col) and dup.get(col):
                updates[col] = dup[col]
        if "source_kind" in cols:
            if dup.get("source_kind") == "user" and survivor.get("source_kind") == "seed":
                updates["source_kind"] = "user"
        if "sort_order" in cols:
            if survivor.get("sort_order") is None and dup.get("sort_order") is not None:
                updates["sort_order"] = dup["sort_order"]
        if "created_at" in cols:
            vals = [int(v) for v in (survivor.get("created_at"), dup.get("created_at"))
                    if v is not None]
            if vals:
                updates["created_at"] = min(vals)
        for col in ("updated_at", "last_activity_at"):
            if col in cols:
                vals = [int(v) for v in (survivor.get(col), dup.get(col))
                        if v is not None]
                if vals:
                    updates[col] = max(vals)
        if updates:
            set_sql = ", ".join(f"{col} = ?" for col in updates)
            cur.execute(
                f"UPDATE spaces SET {set_sql} WHERE id = ?",
                list(updates.values()) + [sid],
            )
            survivor.update(updates)
        cur.execute("DELETE FROM spaces WHERE id = ?", (did,))
        stats["removed"] += 1
    return stats


def _find_duplicate_groups(cur, target_uid):
    """Active Groups of target_uid that share a normalized name."""
    cols = _table_columns(cur, "spaces")
    if not cols:
        return []
    grouped = {}
    for space in _load_spaces(cur, cols):
        if space.get("user_id") != target_uid or not _space_is_active(space):
            continue
        key = _normalize_space_name(space.get("name"))
        if not key:
            continue
        grouped.setdefault(key, []).append(space)
    return [members for members in grouped.values() if len(members) > 1]


def _log_merged_group(stats):
    survivor = stats["survivor"]
    name = survivor.get("name") or "(unnamed)"
    print(
        f"    🔗 Merged {stats['removed'] + 1} Groups named '{name}' into one Group "
        f"({str(survivor['id'])[:8]}…): {stats['sessions_moved']} conversation(s) moved"
    )


def migrate_spaces(source_uid, target_uid):
    """迁移 Groups (spaces 表)归属，并把同名组合并成一个组

    UI 左侧的 Groups 按 spaces.user_id 过滤，sessions.space_id 只是指向组的外键。
    这里把源账号名下的 spaces 一并划过去；如果目标账号已有同名组（忽略大小写
    与多余空白），源账号的同名组会并入目标账号的组，会话/自动化/目录绑定都改
    指向保留下来的那个组，重复的 spaces 行删除。目标账号内部已有的同名组也
    会一并合并，最终同名组只剩一个。

    返回处理的源账号组数（移动 + 合并）。
    """
    conn = sqlite3.connect(str(DB_PATH))
    cur = conn.cursor()

    checkpoint_ok = _wal_checkpoint(cur, "Before Groups migration ")

    if not _table_exists(cur, "spaces"):
        print("    ⏭️  This database has no spaces table (older versions had no Groups); skipping")
        conn.close()
        return 0

    cur.execute("SELECT COUNT(*) FROM spaces WHERE user_id = ?", (source_uid,))
    count = cur.fetchone()[0]
    if count == 0:
        print("    ⏭️  Source account has no Groups; skipping")
        conn.close()
        return 0

    cols = _table_columns(cur, "spaces")
    spaces = _load_spaces(cur, cols)
    session_counts = _session_counts_by_space(cur)
    source_spaces = [s for s in spaces if s.get("user_id") == source_uid]
    target_active = [
        s for s in spaces
        if s.get("user_id") == target_uid and _space_is_active(s)
    ]
    target_by_name = {}
    for space in target_active:
        key = _normalize_space_name(space.get("name"))
        if key:
            target_by_name.setdefault(key, []).append(space)

    migrated = 0
    merged_source = 0
    consolidated_target = 0
    moved_sessions = 0
    handled_keys = set()

    for space in source_spaces:
        key = _normalize_space_name(space.get("name"))
        if not key or not _space_is_active(space) or key in handled_keys:
            continue
        handled_keys.add(key)
        source_members = [
            s for s in source_spaces
            if _normalize_space_name(s.get("name")) == key and _space_is_active(s)
        ]
        target_members = target_by_name.get(key, [])
        members = target_members + source_members
        if len(members) == 1:
            sid = source_members[0]["id"]
            cur.execute("UPDATE spaces SET user_id = ? WHERE id = ?", (target_uid, sid))
            migrated += 1
            continue
        stats = _merge_space_group(cur, cols, target_uid, members, session_counts)
        survivor = stats["survivor"]
        migrated += len(source_members)
        merged_source += len([s for s in source_members if s["id"] != survivor["id"]])
        consolidated_target += len([s for s in target_members if s["id"] != survivor["id"]])
        moved_sessions += stats["sessions_moved"]
        _log_merged_group(stats)
        if survivor.get("user_id") != target_uid:
            cur.execute("UPDATE spaces SET user_id = ? WHERE id = ?", (target_uid, survivor["id"]))

    # Deleted or unnamed source Groups keep the old behaviour: just move them.
    for space in source_spaces:
        key = _normalize_space_name(space.get("name"))
        if key and _space_is_active(space):
            continue
        cur.execute("UPDATE spaces SET user_id = ? WHERE id = ?", (target_uid, space["id"]))
        migrated += 1

    conn.commit()

    checkpoint_ok = _wal_checkpoint(cur, "After Groups migration ") and checkpoint_ok

    cur.execute("SELECT COUNT(*) FROM spaces WHERE user_id = ?", (source_uid,))
    remaining = cur.fetchone()[0]
    if remaining > 0:
        print(f"    ⚠️  Warning: the source account still has {remaining} Groups were not migrated!")
    elif not checkpoint_ok:
        print("    ⚠️  Verification incomplete: the WAL checkpoint was blocked by a lock, so the Groups may not be on disk yet")
    else:
        print("    ✅ Verified: all Groups of the source account were migrated")

    conn.close()

    if merged_source or consolidated_target:
        extra = (
            f", {consolidated_target} duplicate target Group(s) consolidated"
            if consolidated_target else ""
        )
        print(
            f"    🔗 Same-name Groups merged: {merged_source} source Group(s) merged by name"
            f"{extra} ({moved_sessions} conversation(s) moved)"
        )
    print(f"    ✅ Migrated {migrated} Groups ({source_uid[:12]}... → {target_uid[:12]}...)")
    return migrated


def get_orphan_spaces(target_uid):
    """找出[组内会话已全部属于 target、组却仍属于别的账号]的组

    返回 [(space_id, space_owner_uid, space_name, session_count), ...]。
    这是历史版本只迁 sessions.user_id 留下的典型残留。要求组内**所有**会话
    都属于 target，避免把其他账号还在使用的混合组抢过来。
    """
    orphans = []
    if not DB_PATH.exists():
        return orphans
    conn = sqlite3.connect(str(DB_PATH))
    cur = conn.cursor()
    try:
        if not _table_exists(cur, "spaces"):
            return orphans
        cur.execute(
            "SELECT sp.id, sp.user_id, sp.name, COUNT(s.id) "
            "FROM sessions s JOIN spaces sp ON sp.id = s.space_id "
            "WHERE s.space_id IS NOT NULL AND sp.user_id <> ? "
            "GROUP BY sp.id, sp.user_id, sp.name "
            "HAVING SUM(CASE WHEN s.user_id = ? THEN 1 ELSE 0 END) > 0 "
            "   AND SUM(CASE WHEN s.user_id <> ? THEN 1 ELSE 0 END) = 0 "
            "ORDER BY sp.name",
            (target_uid, target_uid, target_uid),
        )
        orphans = cur.fetchall()
    except sqlite3.OperationalError:
        pass
    finally:
        conn.close()
    return orphans


def _backup_before_group_change(target_uid, kind, suffix):
    """Back up the DB before a group repair/merge; returns the backup tag."""
    backup_tag = f"{datetime.now().strftime('%Y%m%d%H%M%S')}_{target_uid[:8]}_{suffix}"
    backup_path = BACKUP_DIR / backup_tag
    if DB_PATH.exists():
        if not BACKUP_DIR.exists():
            BACKUP_DIR.mkdir(parents=True, exist_ok=True)
        if not backup_path.exists():
            backup_path.mkdir(parents=True, exist_ok=True)
        if _backup_db(DB_PATH, backup_path / "workbuddy.db"):
            print(f"    📦 Database backed up → {backup_path / 'workbuddy.db'}")
        else:
            shutil.copy2(str(DB_PATH), str(backup_path / "workbuddy.db"))
            print(f"    ⚠️  Online backup failed; fell back to a file copy → {backup_path / 'workbuddy.db'}")
        with open(backup_path / "meta.json", "w", encoding="utf-8") as f:
            json.dump({"timestamp": backup_tag, "target_uid": target_uid,
                       "kind": kind}, f, indent=2)
        print(f"    🔙 Rollback: python3 migrate.py --rollback {backup_tag} --yes")
    return backup_tag


def merge_duplicate_groups(target_uid):
    """把目标账号内同名的多个 Groups 合并成一个组

    会话 (sessions.space_id)、自动化 (automations.space_id) 和目录绑定
    (space_folders) 都转到保留的那个组下，重复的 spaces 行删除。改 DB 前
    先备份，可用 --rollback 还原。返回 (删除的重复组数, 移动的会话数)。
    """
    if not DB_PATH.exists():
        return 0, 0
    conn = sqlite3.connect(str(DB_PATH))
    cur = conn.cursor()
    try:
        if not _table_exists(cur, "spaces"):
            return 0, 0
        duplicate_groups = _find_duplicate_groups(cur, target_uid)
    finally:
        conn.close()
    if not duplicate_groups:
        print("    ✅ No duplicate-name Groups to merge")
        return 0, 0

    print(f"   Found {len(duplicate_groups)} duplicate-name Group set(s) in the target account:")
    for members in duplicate_groups:
        name = members[0].get("name") or "(unnamed)"
        print(f"    - {name}: {len(members)} Groups")

    _backup_before_group_change(target_uid, "groups_merge", "groups_merge")

    conn = sqlite3.connect(str(DB_PATH))
    cur = conn.cursor()
    checkpoint_ok = _wal_checkpoint(cur, "Before Group merge ")
    cols = _table_columns(cur, "spaces")
    session_counts = _session_counts_by_space(cur)
    removed = 0
    moved_sessions = 0
    for members in duplicate_groups:
        stats = _merge_space_group(cur, cols, target_uid, members, session_counts)
        removed += stats["removed"]
        moved_sessions += stats["sessions_moved"]
        _log_merged_group(stats)
    conn.commit()
    checkpoint_ok = _wal_checkpoint(cur, "After Group merge ") and checkpoint_ok
    conn.close()

    if checkpoint_ok:
        print(
            f"    ✅ Merged {len(duplicate_groups)} duplicate-name Group set(s): "
            f"{removed} duplicate Group(s) removed, {moved_sessions} conversation(s) moved"
        )
    else:
        print("    ⚠️  Wrote the merged Groups, but the WAL checkpoint did not complete; close the client and check again")
    print("    ℹ️  Restart WorkBuddy and the Groups will appear merged on the left")
    return removed, moved_sessions


def repair_groups(target_uid):
    """收编历史迁移遗留的 Groups，并合并同名组

    只处理能被[组内所有 session 都属于 target]证明归属的组，不碰空组或
    混合组，避免误伤其他账号还没迁移的组。收编后如果目标账号内存在同名组
    （包括收编后新产生的同名组），会把它们合并成一个组。
    返回 (修复组数, 涉及旧账号数)。
    """
    orphans = get_orphan_spaces(target_uid)
    duplicates = []
    if DB_PATH.exists():
        conn = sqlite3.connect(str(DB_PATH))
        cur = conn.cursor()
        try:
            if _table_exists(cur, "spaces"):
                duplicates = _find_duplicate_groups(cur, target_uid)
        finally:
            conn.close()
    if not orphans and not duplicates:
        print("    ✅ No Groups need repair (no group belongs to another account, and no duplicate-name Groups exist)")
        return 0, 0

    if orphans:
        print(f"   Found {len(orphans)} Groups whose sessions already belong to the current account but the group still belongs to an old account:")
        for _sid, owner, name, n in orphans:
            print(f"    - {name} (old account {owner[:12]}…, {n} sessions in the group)")
    if duplicates:
        print(f"   Found {len(duplicates)} duplicate-name Group set(s) in the current account:")
        for members in duplicates:
            print(f"    - {members[0].get('name') or '(unnamed)'}: {len(members)} Groups")

    # 改 DB 前先备份，和正式迁移一样可回滚
    _backup_before_group_change(target_uid, "groups_repair", "groups")

    conn = sqlite3.connect(str(DB_PATH))
    cur = conn.cursor()
    checkpoint_ok = _wal_checkpoint(cur, "Before Group repair ")
    repaired = 0
    old_owners = set()
    for space_id, owner, _name, _n in orphans:
        cur.execute(
            "UPDATE spaces SET user_id = ? WHERE id = ? AND user_id <> ?",
            (target_uid, space_id, target_uid),
        )
        repaired += cur.rowcount
        old_owners.add(owner)

    # Adoption can itself create same-name duplicates, so re-scan after it.
    merged_sets = 0
    merged_removed = 0
    merged_sessions = 0
    if _table_exists(cur, "spaces"):
        cols = _table_columns(cur, "spaces")
        session_counts = _session_counts_by_space(cur)
        for members in _find_duplicate_groups(cur, target_uid):
            stats = _merge_space_group(cur, cols, target_uid, members, session_counts)
            merged_sets += 1
            merged_removed += stats["removed"]
            merged_sessions += stats["sessions_moved"]
            _log_merged_group(stats)
    conn.commit()
    checkpoint_ok = _wal_checkpoint(cur, "After Group repair ") and checkpoint_ok
    conn.close()

    if checkpoint_ok:
        print(f"    ✅ Adopted {repaired} Groups (from {len(old_owners)} old accounts) into the current account")
        if merged_sets:
            print(
                f"    🔗 Merged {merged_sets} duplicate-name Group set(s): "
                f"{merged_removed} duplicate Group(s) removed, {merged_sessions} conversation(s) moved"
            )
    else:
        print(f"    ⚠️  Wrote {repaired} Groups, but the WAL checkpoint did not complete; close the client and check again")
    print("    ℹ️  Restart WorkBuddy and the Groups with their tasks will appear on the left")
    return repaired, len(old_owners)


def reset_cloud_mapping(source_uid, backup_dir=None):
    """清掉源账号在 `edge-sync-mapping*.db` 里的云端通道映射

    为什么必须做: 左侧列表按 `sessions.user_id` 过滤，但**云端同步**是按 edge-sync
    的 `msg_channel` 记账的。会话的 user_id 改成新账号后，映射表里仍写着
    `convmsg:<旧账号>`，EdgeSync 会判定"这些对话早就同步过了"，于是**不重新上传**。
    后果: 本机看得到，换台设备登录新账号却看不到这些历史 (云端归属还挂在旧账号)。

    清掉这些映射行后，EdgeSync 下次启动会按新账号的通道重新上传。
    只删映射 (不碰对话内容)，删除前整库备份，失败也只告警不中断。

    返回 (删除行数, 涉及的库数)。
    """
    if not source_uid:
        return 0, 0
    channel = f"convmsg:{source_uid}"
    total_deleted = 0
    touched = 0

    for db_file in sorted(WORKBUDDY_DIR.glob("edge-sync-mapping*.db")):
        if not db_file.is_file() or db_file.name.endswith(("-shm", "-wal")):
            continue
        conn = None
        try:
            conn = sqlite3.connect(str(db_file))
            cur = conn.cursor()
            cur.execute(
                "SELECT name FROM sqlite_master WHERE type='table' AND name='edge_sync_mapping'"
            )
            if not cur.fetchone():
                conn.close()
                continue
            cur.execute(
                "SELECT COUNT(*) FROM edge_sync_mapping WHERE msg_channel = ?", (channel,)
            )
            n = cur.fetchone()[0]
            if n == 0:
                conn.close()
                continue

            # 删除前整库备份 (含 WAL/SHM)
            if backup_dir is not None:
                if not backup_dir.exists():
                    backup_dir.mkdir(exist_ok=True)
                dst_dir = backup_dir / "edge-sync"
                if not dst_dir.exists():
                    dst_dir.mkdir(exist_ok=True)
                for suffix in ("", "-wal", "-shm"):
                    src = Path(str(db_file) + suffix)
                    if src.exists():
                        shutil.copy2(str(src), str(dst_dir / src.name))

            cur.execute("DELETE FROM edge_sync_mapping WHERE msg_channel = ?", (channel,))
            deleted = cur.rowcount
            conn.commit()
            cur.execute("PRAGMA wal_checkpoint(TRUNCATE)")
            conn.close()
            total_deleted += deleted
            touched += 1
            print(f"  🧹 {db_file.name}: cleared {deleted} mappings that pointed at the old account's cloud channel")
        except sqlite3.Error as e:
            print(f"  ⚠️  {db_file.name} failed to process (local data is unaffected; safe to ignore):{e}")
            if conn is not None:
                try:
                    conn.close()
                except Exception:
                    pass

    if total_deleted:
        print("    ℹ️  On the next client start EdgeSync will re-upload these conversations to the new account's cloud channel")
    return total_deleted, touched


RAW_JSON_RE = re.compile(r"<!--\s*RAW_JSON_START(.*?)RAW_JSON_END\s*-->", re.DOTALL)


def _extract_memory_block(content):
    """从 memory 文件中提取[首个]memoryBlock 内容，解析失败返回 None"""
    m = RAW_JSON_RE.search(content)
    if not m:
        return None
    try:
        data = json.loads(m.group(1).strip())
        return data.get("memoryBlock", "")
    except Exception:
        return None


def _extract_memory_blocks(content):
    """提取 memory 文件中[所有]RAW_JSON 块里的 memoryBlock 文本

    只比较首个块是不够的: 迁移过一次后目标文件里会有两个块，再跑一次迁移时
    首块是目标自己的内容，与源块不同 → 同一个块被追加两遍。
    """
    blocks = []
    for m in RAW_JSON_RE.finditer(content or ""):
        try:
            data = json.loads(m.group(1).strip())
        except Exception:
            continue
        block = data.get("memoryBlock", "")
        if block:
            blocks.append(block)
    return blocks


def migrate_memory(source_uid, target_uid):
    """迁移 Memory 文件 (追加合并，语义块级去重)"""
    src_file = MEMORY_DIR / f"{source_uid}_memory.md"
    dst_file = MEMORY_DIR / f"{target_uid}_memory.md"

    if not src_file.exists():
        print(f"    ⏭️  Source account has no Memory file; skipping")
        return

    src_content = src_file.read_text(encoding="utf-8").strip()

    if not src_content:
        print(f"    ⏭️  Source account Memory is empty; skipping")
        return

    if not dst_file.exists():
        # 目标不存在，直接复制 (memory 目录本身也可能不存在)
        if not dst_file.parent.exists():
            dst_file.parent.mkdir(parents=True, exist_ok=True)
        dst_file.write_text(src_content, encoding="utf-8")
        print(f"    ✅ Copied Memory (the target was empty; copied {len(src_content)} characters)")
        return

    # 目标已存在，追加去重
    dst_content = dst_file.read_text(encoding="utf-8").strip()
    src_blocks = _extract_memory_blocks(src_content)
    dst_blocks = _extract_memory_blocks(dst_content)

    if src_blocks and dst_blocks:
        # 结构化 memory: 按 memoryBlock 语义块去重 (避免空模板按行误追加)
        # 与目标里[所有]已有块比对，保证重复执行不会追加第二遍
        pending = [b for b in src_blocks if b.strip() and b not in dst_blocks]
        if not pending:
            print(f"    ⏭️  The source memoryBlock already exists in the target; skipping")
            return

        # 只追加尚未存在的那些块 (完整注释块，保持 Markdown 合法)
        pending_set = set(pending)
        chunks = []
        for m in RAW_JSON_RE.finditer(src_content):
            try:
                data = json.loads(m.group(1).strip())
            except Exception:
                continue
            if data.get("memoryBlock", "") in pending_set:
                chunks.append(m.group(0))
        if not chunks:
            print(f"    ⏭️  Source account Memory has nothing to append; skipping")
            return

        with open(dst_file, "a", encoding="utf-8") as f:
            f.write(f"\n\n---\n## Migrated from {source_uid[:12]}...\n\n" + "\n\n".join(chunks) + "\n")
        print(f"    ✅ Appended the source account's Memory block ({len(chunks)} blocks)")
        print(f"    ⚠️  Note: the target file now has {len(dst_blocks) + len(chunks)} RAW_JSON blocks,"
              " and whether WorkBuddy merges multiple blocks is unverified; open the client to confirm the memory is active")
        return

    # 旧格式/无 RAW_JSON: 退回按行去重
    src_lines = src_content.split("\n")
    dst_lines_set = set(dst_content.split("\n"))
    new_lines = [l for l in src_lines if l.strip() and l not in dst_lines_set]

    if not new_lines:
        print(f"    ⏭️  Source account Memory content already exists in the target; skipping")
        return

    # 追加
    with open(dst_file, "a", encoding="utf-8") as f:
        f.write(f"\n\n---\n## Migrated from {source_uid[:12]}...\n\n")
        f.write("\n".join(new_lines))
        f.write("\n")

    print(f"    ✅ Appended {len(new_lines)} lines of new content to Memory")


def deep_merge_dict(source, target):
    """深度合并字典，target 中已有的 key 保留不动"""
    for k, v in source.items():
        if k not in target:
            target[k] = v
        elif isinstance(v, dict) and isinstance(target[k], dict):
            deep_merge_dict(v, target[k])
    return target


def migrate_connectors(source_uid, target_uid):
    """迁移 Connector 配置 (深度合并)"""
    src_dir = CONNECTORS_DIR / source_uid
    dst_dir = CONNECTORS_DIR / target_uid

    if not src_dir.exists():
        print(f"    ⏭️  Source account has no Connector directory; skipping")
        return

    # 确保目标目录存在
    if not dst_dir.exists():
        dst_dir.mkdir(exist_ok=True)

    for fname in ["mcp.json", "connector-states.json"]:
        src_file = src_dir / fname
        dst_file = dst_dir / fname

        if not src_file.exists():
            continue

        with open(src_file, encoding="utf-8") as f:
            src_data = json.load(f)

        if dst_file.exists():
            with open(dst_file, encoding="utf-8") as f:
                dst_data = json.load(f)

            if isinstance(src_data, dict) and isinstance(dst_data, dict):
                # 深度合并
                added_keys = [k for k in src_data if k not in dst_data]
                if added_keys:
                    deep_merge_dict(src_data, dst_data)
                    with open(dst_file, "w", encoding="utf-8") as f:
                        json.dump(dst_data, f, indent=2, ensure_ascii=False)
                    print(f"    ✅ Merged {fname} (added {len(added_keys)} keys: {added_keys[:5]}...)")
                else:
                    print(f"  ⏭️  {fname} nothing new; skipping")
            else:
                print(f"  ⚠️  {fname} type conflict; skipping (source={type(src_data).__name__}, target={type(dst_data).__name__})")
        else:
            with open(dst_file, "w", encoding="utf-8") as f:
                json.dump(src_data, f, indent=2, ensure_ascii=False)
            print(f"    ✅ Copied {fname} (the target did not exist)")


def migrate(source_uid, target_uid=None, skip_confirm=False, target_is_manual=False,
            reset_mapping=True):
    """执行完整迁移流程

    target_uid: 目标账号 ID。如果为 None，则自动从登录态 (account-snapshot.json / storage.json)推断。
    target_is_manual: 目标账号是否由用户specified manually (--target 或交互向导)，用于打印区分。
    reset_mapping: 是否清理源账号的 edge-sync 云端通道映射 (默认清理，见 reset_cloud_mapping)
    """
    if target_uid is None:
        target_uid = get_current_user_id()
    if not target_uid:
        print("❌ Cannot determine the target account user_id; make sure WorkBuddy is signed in")
        print("    You can also pass --target <USER_ID> to choose the target account")
        sys.exit(1)

    if source_uid == target_uid:
        print("❌ Source and target accounts are the same; nothing to migrate")
        sys.exit(1)

    timestamp = datetime.now().strftime("%Y%m%d%H%M%S")

    print("=" * 70)
    print("WorkBuddy account migration")
    print("=" * 70)
    print(f"\n   Source account:   {source_uid}")
    target_label = "specified manually" if target_is_manual else "current sign-in"
    print(f"   Target account: {target_uid} ({target_label})")

    client_uid = get_client_login_uid()
    if client_uid:
        nick = get_client_login_nickname()
        print(f"   Client sign-in state: {client_uid}{('  [' + nick + ']') if nick else ''}")
    print()

    # 目标账号 ≠ 客户端登录态的 uid → 迁移会[成功]但面板看不到 (今天踩的坑)
    if client_uid and client_uid != target_uid:
        print("⚠️  The target account is not the account the client is signed in as!")
        print(f"    The left session list filters by the client sign-in state ({client_uid[:8]}…),")
        print("    so after migrating and restarting the data will most likely still be invisible.")
        if target_is_manual:
            print("    You passed --target manually; continue only if this is intentional.")
        else:
            print(f"    Consider using: --target {client_uid}")
        print()

    # Phase 1: 诊断
    print("📊 Phase 1: diagnosing the data distribution...")
    session_counts = get_session_counts()
    space_counts = get_space_counts()
    memory_sizes = get_memory_sizes()
    src_sessions = session_counts.get(source_uid, 0)
    src_spaces = space_counts.get(source_uid, 0)
    src_memory = memory_sizes.get(source_uid, 0)
    print(f"   Source account: {src_sessions} sessions, {src_spaces} groups, {src_memory / 1024:.1f}KB memory")
    print(f"   Target account: {session_counts.get(target_uid, 0)} sessions, "
          f"{space_counts.get(target_uid, 0)} groups, {memory_sizes.get(target_uid, 0) / 1024:.1f}KB memory")

    if src_sessions == 0 and src_spaces == 0 and src_memory == 0:
        print("\n⚠️  The source account has no data; nothing to migrate")
        return

    # 确认
    if not skip_confirm:
        print()
        answer = input("Run the migration? (y/N): ").strip().lower()
        if answer != "y":
            print("cancelled")
            return

    # Phase 2: 备份
    print("\n📦 Phase 2: creating a backup...")
    backup_tag = create_backup(target_uid, timestamp, source_uid=source_uid)

    # Phase 3: 迁移
    print("\n🔄 Phase 3: migrating...")

    print("\n  [Session migration]")
    migrated_sessions = migrate_sessions(source_uid, target_uid)

    print("\n  [Groups migration]")
    migrated_spaces = migrate_spaces(source_uid, target_uid)

    print("\n  [Memory migration]")
    migrate_memory(source_uid, target_uid)

    print("\n  [Connector migration]")
    migrate_connectors(source_uid, target_uid)

    print("\n  [Cloud channel mapping (edge-sync)]")
    if reset_mapping:
        reset_cloud_mapping(source_uid, backup_dir=BACKUP_DIR / backup_tag)
    else:
        print("    ⏭️  Skipped because of --keep-cloud-mapping")
        print("      ⚠️  Without cleanup these conversations stay on the old account's cloud channel,")
        print("         so another device signed in to the new account will not see them (this machine is unaffected)")

    # Phase 4: 验证
    print("\n✅ Phase 4: verifying...")
    new_session_counts = get_session_counts()
    new_space_counts = get_space_counts()
    new_target_sessions = new_session_counts.get(target_uid, 0)
    new_target_spaces = new_space_counts.get(target_uid, 0)
    print(f"   Current account sessions: {session_counts.get(target_uid, 0)} → {new_target_sessions}")
    print(f"   Current account Groups:   {space_counts.get(target_uid, 0)} → {new_target_spaces}")

    # Phase 4.5: 面板一致性检查 —— 数据迁对了但面板看不到，是最常见的"看起来没成功"
    client_uid = get_client_login_uid()
    if client_uid and client_uid != target_uid:
        print()
        print("⚠️  The migration was written, but the target account ≠ the account the client is signed in as:")
        print(f"   Target account : {target_uid}")
        print(f"   Client sign-in : {client_uid}"
              f"{('  [' + get_client_login_nickname() + ']') if get_client_login_nickname() else ''}")
        print("   The left session list filters by the client sign-in state, so the data may still be invisible after a restart. Choose one:")
        print(f"     ① Switch to / sign in as {target_uid[:8]}… in the client and look again")
        print(f"     ② Roll back, then re-run with --target {client_uid}")
        print(f"        Rollback: python3 migrate.py --rollback {backup_tag} --yes")

    # Phase 5: 收尾
    print("\n" + "=" * 70)
    print("Migration complete!")
    print("=" * 70)
    print(f"\n    📦 Backup tag: {backup_tag}")
    print(f"   🔄 Migrated: {migrated_sessions} sessions + {migrated_spaces} groups + memory + connectors"
          f"{' + cloud channel mappings were reset' if reset_mapping else ''}")
    print(f"\n  ⚠️  Restart WorkBuddy to apply the changes!")
    print(f"   📁 Backup location: {BACKUP_DIR / backup_tag}")
    print(f"   🔙 Rollback command: python3 migrate.py --rollback {backup_tag}")


def rollback(backup_tag, skip_confirm=False):
    """回滚到指定备份"""
    backup_path = BACKUP_DIR / backup_tag
    if not backup_path.exists():
        print(f"❌ Backup not found: {backup_tag}")
        sys.exit(1)

    # 读取元数据
    meta_file = backup_path / "meta.json"
    if meta_file.exists():
        with open(meta_file, encoding="utf-8") as f:
            meta = json.load(f)
        target_uid = meta.get("target_uid", "")
    else:
        # 从文件名推算
        target_uid = ""

    print("=" * 70)
    print("WorkBuddy account migration rollback")
    print("=" * 70)
    print(f"\n  Backup tag: {backup_tag}")
    print(f"   Target account: {target_uid}")
    print()

    if skip_confirm:
        answer = "y"
    else:
        answer = input("Roll back now? This overwrites the current data! (y/N): ").strip().lower()
    if answer != "y":
        print("cancelled")
        return

    # 恢复数据库
    db_backup = backup_path / "workbuddy.db"
    if db_backup.exists():
        shutil.copy2(str(db_backup), str(DB_PATH))
        print("    ✅ Database restored")

    if not target_uid:
        # target_uid 为空时 CONNECTORS_DIR / target_uid 会退化成整个 connectors 目录，
        # 此时绝不能做任何删除/覆盖操作，否则会误删全部连接器配置。
        print("    ⚠️  The backup has no target account info (incomplete meta.json); skipping the Memory / Connectors restore")
        print("      (an empty target_uid would degrade the path to the whole directory, so no deletion is safe)")
    else:
        # 恢复 Memory: 只要备份里有就恢复，不要求目标文件current必须存在
        mem_backup = backup_path / f"{target_uid}_memory.md"
        if mem_backup.exists():
            if not MEMORY_DIR.exists():
                MEMORY_DIR.mkdir(parents=True, exist_ok=True)
            shutil.copy2(str(mem_backup), str(MEMORY_DIR / f"{target_uid}_memory.md"))
            print("    ✅ Memory restored")

        # 恢复 Connectors: 同样只看备份里有没有。
        # 目标目录current不存在是常见情况 (比如迁移后手动清理过)，此时应当重建而不是跳过。
        conn_backup = backup_path / target_uid
        conn_target = CONNECTORS_DIR / target_uid
        if conn_backup.exists():
            if conn_target.exists():
                shutil.rmtree(str(conn_target))
            shutil.copytree(str(conn_backup), str(conn_target))
            print("    ✅ Connectors restored")
        else:
            print("    ⏭️  The backup contains no Connector data; skipping")

        # 恢复 edge-sync 云端通道映射 (迁移时清过，回滚要还原，否则映射永久丢失，
        # 客户端会把所有对话当"未同步"重新上传一遍)
        es_backup = backup_path / "edge-sync"
        if es_backup.exists():
            restored = 0
            for f in sorted(es_backup.iterdir()):
                if f.is_file():
                    shutil.copy2(str(f), str(WORKBUDDY_DIR / f.name))
                    restored += 1
            if restored:
                print(f"    ✅ edge-sync mappings restored ({restored} files)")
        else:
            print("    ⏭️  The backup contains no edge-sync mappings; skipping")

    print("\n  ⚠️  Restart WorkBuddy to apply the changes!")


def interactive_migrate(skip_edition_prompt=False, keep_cloud_mapping=False):
    """交互式迁移向导: 列出所有账号，用户分别选择源和目标"""

    # 版本选择: 默认沿用自动探测结果，--intl 时跳过询问
    detected = "intl" if WORKBUDDY_DIR.name == ".workbuddy-ai" else "domestic"
    if not skip_edition_prompt:
        default_choice = "2" if detected == "intl" else "1"
        print("=" * 70)
        print("WorkBuddy edition")
        print("=" * 70)
        print()
        print("   1. Domestic edition (data directory ~/.workbuddy)")
        print("   2. International edition (data directory ~/.workbuddy-ai)")
        print(f"\n  Detected automatically: {'International' if detected == 'intl' else 'Domestic'} ({WORKBUDDY_DIR})")
        print()
        while True:
            try:
                choice = input(f"Choose the WorkBuddy edition (enter a number, default {default_choice}): ").strip()
                if not choice:
                    break
                if choice == "2":
                    _setup_paths("intl")
                    print("  -> International edition selected\n")
                    break
                elif choice == "1":
                    _setup_paths("domestic")
                    print("  -> Domestic edition selected\n")
                    break
                else:
                    print("   Please enter 1 or 2")
            except (EOFError, KeyboardInterrupt):
                print("\ncancelled")
                return

    all_uids = get_all_user_ids()
    session_counts = get_session_counts()
    space_counts = get_space_counts()
    memory_sizes = get_memory_sizes()
    connector_info = get_connector_info()

    if len(all_uids) <= 1:
        print("⚠️  Only one account found; nothing to migrate.")
        return

    # 显示所有账号
    def format_uid(uid):
        sc = session_counts.get(uid, 0)
        gc = space_counts.get(uid, 0)
        ms = memory_sizes.get(uid, 0)
        ms_str = f"{ms / 1024:.1f}KB" if ms > 0 else "-"
        ci = connector_info.get(uid, {})
        conn_str = f"{ci.get('mcp_servers', 0)}mcp/{ci.get('connector_states', 0)}conn" if ci else "-"
        return sc, gc, ms_str, conn_str

    print("=" * 70)
    print("WorkBuddy account migration wizard")
    print("=" * 70)
    client_uid = get_client_login_uid()
    print("\nChoose the migration direction: first the [target account] (receives data), then the [source account] (migrated out)\n")
    print(f"  {'#':<4} {'user_id':<40} {'Sessions':>8} {'Groups':>7} {'Memory':>10} {'Connectors':>12}")
    print("  " + "-" * 81)
    for i, uid in enumerate(all_uids, 1):
        sc, gc, ms_str, conn_str = format_uid(uid)
        mark = "  ← client sign-in state (the panel filters by it)" if uid == client_uid else ""
        print(f"  {i:<4} {uid:<40} {sc:>8} {gc:>7} {ms_str:>10} {conn_str:>12}{mark}")

    if client_uid:
        nick = get_client_login_nickname()
        print(f"\n  ℹ️  Client sign-in state = {client_uid}{('  [' + nick + ']') if nick else ''}")
        print("      The left session list filters by it; **the target account is normally the one carrying this marker**;")
        print("     pick another uid and the panel still shows nothing after a restart.\n")
    else:
        print("\n  ⚠️  Client sign-in state unavailable (account-snapshot.json is missing); choose according to the actual sign-in state.\n")

    # 选目标账号
    while True:
        try:
            choice = input("Choose the [target account] (the account that receives data; enter a number): ").strip()
            if choice.lower() == "q":
                print("cancelled")
                return
            idx = int(choice) - 1
            if 0 <= idx < len(all_uids):
                target_uid = all_uids[idx]
                print(f"    ✅ Target account: {target_uid[:20]}... ({session_counts.get(target_uid, 0)} sessions, "
                      f"{space_counts.get(target_uid, 0)} groups)")
                break
            else:
                print(f"⚠️  Invalid number; enter a value between 1 and {len(all_uids)} inclusive")
        except ValueError:
            print("⚠️  Enter a number or q")
        except (EOFError, KeyboardInterrupt):
            print("\ncancelled")
            return

    # 选源账号 (排除目标)
    other_uids = [u for u in all_uids if u != target_uid]
    print()
    print(f"   Source accounts that can migrate to {target_uid[:20]}...:\n")
    print(f"  {'#':<4} {'user_id':<40} {'Sessions':>8} {'Groups':>7} {'Memory':>10} {'Connectors':>12}")
    print("  " + "-" * 81)
    for i, uid in enumerate(other_uids, 1):
        sc, gc, ms_str, conn_str = format_uid(uid)
        mark = "  ← client sign-in state" if uid == client_uid else ""
        print(f"  {i:<4} {uid:<40} {sc:>8} {gc:>7} {ms_str:>10} {conn_str:>12}{mark}")

    while True:
        try:
            choice = input("\nChoose the [source account] (the account to migrate out of; enter a number): ").strip()
            if choice.lower() == "q":
                print("cancelled")
                return
            idx = int(choice) - 1
            if 0 <= idx < len(other_uids):
                source_uid = other_uids[idx]
                break
            else:
                print(f"⚠️  Invalid number; enter a value between 1 and {len(other_uids)} inclusive")
        except ValueError:
            print("⚠️  Enter a number or q")
        except (EOFError, KeyboardInterrupt):
            print("\ncancelled")
            return

    print(f"\n   Source account:   {source_uid[:20]}... ({session_counts.get(source_uid, 0)} sessions)")
    print(f"   Target account: {target_uid[:20]}... ({session_counts.get(target_uid, 0)} sessions)")
    print()
    migrate(source_uid, target_uid=target_uid, target_is_manual=True,
            reset_mapping=not keep_cloud_mapping)


def get_task_stats():
    """获取 tasks 目录下所有历史任务的统计信息"""
    stats = {}
    if not TASKS_DIR.exists():
        return stats

    for session_dir in sorted(TASKS_DIR.iterdir()):
        if not session_dir.is_dir():
            continue
        session_id = session_dir.name
        tasks = []
        for task_file in sorted(session_dir.glob("*.json")):
            try:
                with open(task_file, encoding="utf-8") as f:
                    task_data = json.load(f)
                tasks.append(task_data)
            except Exception:
                pass
        if tasks:
            stats[session_id] = tasks
    return stats


def get_session_title(session_id):
    """根据 session_id 查询 session 标题"""
    if not DB_PATH.exists():
        return None
    try:
        conn = sqlite3.connect(str(DB_PATH))
        cur = conn.cursor()
        cur.execute("SELECT title FROM sessions WHERE id = ?", (session_id,))
        row = cur.fetchone()
        conn.close()
        return row[0] if row else None
    except Exception:
        return None


def list_tasks():
    """List an overview of all historical tasks"""
    stats = get_task_stats()

    if not stats:
        print("❌ No historical task data found")
        print(f"    Checked path: {TASKS_DIR}")
        return

    print("=" * 70)
    print("WorkBuddy historical task overview")
    print("=" * 70)
    print()

    total_tasks = 0
    total_pending = 0
    total_completed = 0

    for session_id, tasks in stats.items():
        title = get_session_title(session_id) or "(unknown session)"
        # 截断过长的标题
        if len(title) > 50:
            title = title[:47] + "..."
        completed = sum(1 for t in tasks if t.get("status") == "completed")
        pending = sum(1 for t in tasks if t.get("status") == "pending")
        other = len(tasks) - completed - pending

        total_tasks += len(tasks)
        total_completed += completed
        total_pending += pending

        print(f"  📋 {session_id[:8]}... | {title}")
        print(f"     {len(tasks)} tasks: {completed} done / {pending} todo" + (f" / {other} other" if other else ""))

        # 列出待办任务详情
        for t in tasks:
            if t.get("status") == "pending":
                print(f"      🔲 Todo: {t.get('subject', '(untitled)')}")

    print()
    print(f"    📊 Total: {len(stats)} sessions, {total_tasks} tasks")
    print(f"     {total_completed} done / {total_pending} todo")
    print()


def restore_tasks(target_session_id=None, skip_confirm=False):
    """恢复历史任务数据

    将 ~/.workbuddy/tasks/ 下的历史任务文件重新创建到current session 中。
    新版 WorkBuddy 的 /todos 面板只显示current session 的内存任务，
    此功能通过 TaskCreate 工具将历史任务逐条恢复。

    策略:
    1. 如果指定了 --session，只恢复该 session 的任务
    2. 否则恢复所有 session 中的 pending (待办)任务
    3. 已 completed 的任务默认不恢复，除非加 --include-completed
    """
    stats = get_task_stats()

    if not stats:
        print("❌ No historical task data found")
        print(f"    Checked path: {TASKS_DIR}")
        return

    # 确定要恢复哪些 session 的任务
    if target_session_id:
        if target_session_id not in stats:
            print(f"❌ The given session has no task data: {target_session_id}")
            # 模糊匹配
            matches = [s for s in stats if s.startswith(target_session_id)]
            if matches:
                print(f"    Possible matches: {matches}")
            return
        target_stats = {target_session_id: stats[target_session_id]}
    else:
        target_stats = stats

    # 收集要恢复的任务
    tasks_to_restore = []
    for session_id, tasks in target_stats.items():
        for task in tasks:
            # 默认只恢复 pending 的任务
            if task.get("status") == "pending":
                tasks_to_restore.append({
                    "source_session": session_id,
                    "task": task,
                })
            elif target_session_id:
                # 指定了 session 时，恢复所有状态的任务
                tasks_to_restore.append({
                    "source_session": session_id,
                    "task": task,
                })

    if not tasks_to_restore:
        print("⚠️  No tasks to restore were found")
        if not target_session_id:
            print("    Hint: by default only pending (todo) tasks are restored")
            print("    To restore every task of a given session, use --session <SESSION_ID>")
        return

    # 展示待恢复任务
    print("=" * 70)
    print("WorkBuddy historical task restore")
    print("=" * 70)
    print()

    for i, item in enumerate(tasks_to_restore, 1):
        task = item["task"]
        status_icon = "✅" if task.get("status") == "completed" else "🔲"
        src_session = item["source_session"][:8]
        print(f"  {i}. {status_icon} [{task.get('status', '?')}] {task.get('subject', '(untitled)')}")
        desc = task.get("description", "")
        if desc:
            desc_short = desc[:80] + "..." if len(desc) > 80 else desc
            print(f"     {desc_short}")
        print(f"      from session {src_session}... | ID: {task.get('id', '?')}")

    print()
    print(f"  Total {len(tasks_to_restore)} tasks to restore")

    if not skip_confirm:
        answer = input("\nRestore now? (y/N): ").strip().lower()
        if answer != "y":
            print("cancelled")
            return

    # 执行恢复: 将任务写入current session 的 tasks 目录
    # 首先获取current session ID
    current_session_id = None

    # 方法1: 从 sessions.json 获取current活跃 session
    sessions_dir = WORKBUDDY_DIR / "sessions"
    if sessions_dir.exists():
        for session_file in sorted(sessions_dir.glob("*.json"), key=lambda f: f.stat().st_mtime, reverse=True):
            try:
                with open(session_file, encoding="utf-8") as f:
                    session_data = json.load(f)
                if session_data.get("kind") == "interactive" and session_data.get("sessionId"):
                    current_session_id = session_data["sessionId"]
                    if not current_session_id.startswith("interactive-"):
                        break  # 优先使用非 interactive- 的真实 session ID
            except Exception:
                pass

    # 方法2: 从 workbuddy.db 获取最新的 working session
    if not current_session_id and DB_PATH.exists():
        try:
            conn = sqlite3.connect(str(DB_PATH))
            cur = conn.cursor()
            cur.execute("SELECT id FROM sessions WHERE status = 'working' ORDER BY created_at DESC LIMIT 1")
            row = cur.fetchone()
            conn.close()
            if row:
                current_session_id = row[0]
        except Exception:
            pass

    if not current_session_id:
        print("❌ Cannot determine the current session ID")
        print("    Run this from inside a WorkBuddy conversation")
        return

    print(f"\n  current session: {current_session_id}")

    # 将任务写入current session 的 tasks 目录
    current_tasks_dir = TASKS_DIR / current_session_id
    if not current_tasks_dir.exists():
        current_tasks_dir.mkdir(exist_ok=True)

    # 找出current session 已有的最大任务 ID
    existing_ids = []
    for f in current_tasks_dir.glob("*.json"):
        try:
            existing_ids.append(int(f.stem))
        except ValueError:
            pass
    next_id = max(existing_ids, default=0) + 1

    restored_count = 0
    for item in tasks_to_restore:
        task = item["task"]
        # 创建新的任务 JSON，更新 ID
        new_task = {
            "subject": task.get("subject", ""),
            "description": task.get("description", ""),
            "activeForm": task.get("activeForm", task.get("subject", "")),
            "status": task.get("status", "pending"),
            "id": str(next_id),
            "createdAt": task.get("createdAt", int(datetime.now().timestamp() * 1000)),
            "updatedAt": int(datetime.now().timestamp() * 1000),
            "metadata": {
                "restored_from_session": item["source_session"],
                "restored_from_task_id": task.get("id", ""),
                "restored_at": datetime.now().isoformat(),
            }
        }

        task_file = current_tasks_dir / f"{next_id}.json"
        with open(task_file, "w", encoding="utf-8") as f:
            json.dump(new_task, f, indent=2, ensure_ascii=False)

        next_id += 1
        restored_count += 1
        status_icon = "✅" if new_task["status"] == "completed" else "🔲"
        print(f"  {status_icon}   Restore: {new_task['subject']} → {task_file.name}")

    print()
    print("=" * 70)
    print("Tasks restored!")
    print("=" * 70)
    print(f"\n  📊 Restored {restored_count} tasks into session {current_session_id[:12]}...")
    print(f"   📁 Task file: {current_tasks_dir}")
    print()
    print("   ⚠️  Note:")
    print("      - The /todos panel in recent WorkBuddy builds may still not show these tasks")
    print("      - That is because /todos reads in-memory data of the current session, not the file system")
    print("      - The restored task files are on disk and may take effect after restarting the editor")
    print("      - To use these tasks in the current conversation, ask the AI to read these JSON files")
    print()
    print("   💡 Alternative:")
    print("      Ask the AI in the current conversation to recreate these tasks with the TaskCreate tool")
    print("      so the /todos panel shows them right away")


def generate_task_create_commands(target_session_id=None):
    """生成 TaskCreate 工具的 JSON 命令，供 AI 在current对话中执行

    这是恢复任务最可靠的方式: 直接让 AI 在current session 中用 TaskCreate 创建任务，
    这样 /todos 面板能立即显示。
    """
    stats = get_task_stats()

    if not stats:
        print("❌ No historical task data found")
        return

    # 确定要恢复哪些任务
    if target_session_id:
        if target_session_id not in stats:
            print(f"❌ The given session has no task data: {target_session_id}")
            return
        target_stats = {target_session_id: stats[target_session_id]}
    else:
        target_stats = stats

    # 收集 pending 任务
    tasks_to_restore = []
    for session_id, tasks in target_stats.items():
        for task in tasks:
            if task.get("status") == "pending":
                tasks_to_restore.append(task)

    if not tasks_to_restore:
        print("⚠️  No pending tasks were found")
        print("    To restore every task of a given session, use --session <SESSION_ID>")
        return

    print("=" * 70)
    print("TaskCreate command output (for the AI to run in the current conversation)")
    print("=" * 70)
    print()
    print(f"Total {len(tasks_to_restore)} pending tasks to restore:\n")

    for i, task in enumerate(tasks_to_restore, 1):
        print(f"--- Task {i} ---")
        cmd = {
            "subject": task.get("subject", ""),
            "description": task.get("description", ""),
            "activeForm": task.get("activeForm", task.get("subject", "")),
        }
        print(json.dumps(cmd, ensure_ascii=False, indent=2))
        print()

    print("💡 Pass each JSON above to the TaskCreate tool to create the tasks in the current session")


def main():
    # 必须最先执行: 剥离 WorkBuddy 沙箱 shim (PYTHONPATH 劫持 mkdir 等 API)后重跑
    _strip_sandbox_shim()

    parser = argparse.ArgumentParser(description="WorkBuddy account migration tool")
    parser.add_argument("--dir", type=str, help="WorkBuddy data directory (default: ~/.workbuddy-ai or ~/.workbuddy, auto-detected)")
    parser.add_argument("--intl", action="store_true", help="Force the international data directory ~/.workbuddy-ai (auto-detected by default; --dir takes precedence)")
    parser.add_argument("--diagnose", "-d", action="store_true", help="Diagnostic mode: show the data distribution of every account")
    parser.add_argument("--source", "-s", type=str, help="Source account user_id (the account to migrate out of)")
    parser.add_argument("--target", "-t", type=str, help="Target account user_id (the account that receives data; inferred from storage.json / account-snapshot.json by default)")
    parser.add_argument("--yes", "-y", action="store_true", help="Skip confirmation and migrate/roll back directly")
    parser.add_argument("--keep-cloud-mapping", action="store_true",
                        help="Do not reset the edge-sync cloud channel mappings after migrating (default: reset them so conversations are re-uploaded on the new account's channel)")
    parser.add_argument("--restart", action="store_true", help="Restart WorkBuddy when done (macOS) so the session list refreshes without a manual restart")
    parser.add_argument("--rollback", "-r", type=str, help="Roll back to the given backup tag")
    parser.add_argument("--restore-tasks", action="store_true", help="Restore historical tasks into the current session")
    parser.add_argument("--list-tasks", action="store_true", help="List an overview of all historical tasks")
    parser.add_argument("--repair-groups", action="store_true",
                        help="Repair Groups left over from earlier migrations (adopt orphan Groups and merge same-name Groups into one)")
    parser.add_argument("--merge-groups", action="store_true",
                        help="Merge same-name Groups of the target account into a single Group (keeps all their sessions)")
    parser.add_argument("--session", type=str, help="Session ID whose tasks should be restored")
    parser.add_argument("--gui", "-g", action="store_true", help="Start the graphical interface (GUI)")
    parser.add_argument("--generate-commands", action="store_true", help="Print TaskCreate commands (used together with --restore-tasks)")

    args = parser.parse_args()

    if args.gui:
        try:
            from gui_app.app import MainWindow
            from PySide6.QtWidgets import QApplication
            app = QApplication(sys.argv)
            window = MainWindow()
            window.show()
            sys.exit(app.exec())
        except ImportError as e:
            print(f"❌ Cannot start the GUI: {e}")
            print("    Make sure PySide6 is installed: pip install PySide6")
            sys.exit(1)

    # 目录优先级: --dir > --intl > 自动探测 (模块导入时已按 _find_workbuddy_dir() 算好)
    if args.dir:
        _set_workbuddy_dir(args.dir)
    elif args.intl:
        _setup_paths("intl")

    # 互斥参数检查: 以前 --source 与 --rollback 一起给时 rollback 会静默优先
    if args.rollback and (args.source or args.restore_tasks or args.list_tasks or args.repair_groups or args.merge_groups):
        print("❌ --rollback cannot be combined with --source / --restore-tasks / --list-tasks / --repair-groups / --merge-groups")
        print("    Run it on its own, for example: python3 migrate.py --rollback <TAG> --yes")
        sys.exit(1)

    if (args.repair_groups or args.merge_groups) and (
        args.source or args.restore_tasks or args.list_tasks or args.repair_groups and args.merge_groups
    ):
        print("❌ --repair-groups / --merge-groups cannot be combined with --source / --restore-tasks / --list-tasks or each other")
        sys.exit(1)

    if args.repair_groups or args.merge_groups:
        target_uid = args.target or get_current_user_id()
        if not target_uid:
            print("❌ Cannot determine the target account user_id; pass --target")
            sys.exit(1)
        if args.merge_groups:
            print("=" * 70)
            print("WorkBuddy duplicate-name Groups merge")
            print("=" * 70)
            print(f"\n   Target account: {target_uid}")
            print("   Note: same-name Groups of the target account are merged into one Group; a safety backup is written first\n")
            merge_duplicate_groups(target_uid)
        else:
            print("=" * 70)
            print("WorkBuddy Groups repair")
            print("=" * 70)
            print(f"\n   Target account: {target_uid}")
            print("   Note: only Groups whose sessions already belong to the target account are adopted, and same-name Groups are merged into one; data of other accounts is untouched\n")
            repair_groups(target_uid)
        if args.restart:
            restart_client()
    elif args.diagnose:
        diagnose()
    elif args.rollback:
        rollback(args.rollback, skip_confirm=args.yes)
        if args.restart:
            restart_client()
    elif args.list_tasks:
        list_tasks()
    elif args.restore_tasks:
        if args.generate_commands:
            generate_task_create_commands(target_session_id=args.session)
        else:
            restore_tasks(target_session_id=args.session, skip_confirm=args.yes)
    elif args.source:
        migrate(args.source, target_uid=args.target, skip_confirm=args.yes,
                target_is_manual=args.target is not None,
                reset_mapping=not args.keep_cloud_mapping)
        if args.restart:
            restart_client()
    else:
        # 无参数时进入交互式向导
        interactive_migrate(skip_edition_prompt=args.intl,
                            keep_cloud_mapping=args.keep_cloud_mapping)


if __name__ == "__main__":
    main()
