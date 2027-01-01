"""P10.19 增量源代码、双端执行回执和实窗矩形检查。仅使用标准库。"""

import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
REQUIRED = {
    "desktop_tool_inputs_match_registered_contracts",
    "assist_feed::tests::stop_mid_snapshot_resumes_after_only_the_delivered_gap",
    "assist_feed::tests::unchanged_truncated_snapshot_can_finish_without_heartbeat",
    "pages::page_history_distinguishes_denial_conflict_success_and_lost_readback",
    "pages::diff_pages_success_restores_original_page_without_writes",
    "history::tests::rejected_script_intent_records_its_numeric_request_without_private_detail",
    "business_history::desktop_cli_and_approved_mcp_commit_same_demo_change_and_share_history",
    "business_history::occupied_demo_lease_rejects_all_three_sources_with_same_diagnostic_and_history",
    "tests::untrusted_parent_canary_is_not_shared",
    "tests::history_loss_visible_across_writers_and_reopen",
    "history::tests::business_refusal_over_successful_transport_is_failed",
    "adapter_config::history_tests::business_refusals_never_finish_done",
    "replayed_failed_batch_keeps_receipt_order_and_device_calls",
    "history::tests::takeover_unrecovered_keeps_one_open_history",
    "task_timeline_agrees_across_desktop_cli_and_approved_mcp",
    "assist_view::tests::direct_and_protocol_cursor_commands_agree_at_boundaries",
    "takeover::tests::faults::rollback_retry_disconnect_cannot_erase_unrestored_evidence",
    "takeover::tests::faults::stop_sequences_never_reissue_in_flight_writes",
    "history::tests::restart_and_read_only_history",
    "tests::restart_and_read_only_history",
    "store::full_database_cannot_publish_a_false_terminal",
    "tests::abrupt_exit_keeps_committed_prefix_without_terminal",
    "tests::long_session_archives_whole_completed_tasks_only",
    "interaction::tests::byte_budget_eviction_retry_does_not_call_device",
    "interaction::tests::cancelled_takeover_stays_blocked_after_late_in_flight_completion",
    "interaction::tests::takeover_stays_isolated_when_interaction_audit_fails",
    "desktop_takeover_revokes_cli_without_replaying_changes",
    "all_desktop_tools_reconcile_manual_denial_and_takeover_with_mcp",
}
MAX_LINES, MAX_BRANCHES, BLOCK = 800, 19, 24
# 屏蔽字面量和注释，保留行号。只做词法近似，编译和行为由原门禁负责。
MASK = re.compile(
    r"""//[^\n]*|/\*.*?\*/|\br(\#*)".*?"\1|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])' """, re.S | re.X
)
FUNCTION = re.compile(r"\bfn\s+(\w+)[^;{]*\{")
BRANCH = re.compile(r"\b(?:if|while|for|loop)\b|&&|\|\||=>|\?")
UNTYPED = re.compile(r"\s*(?:(?:std::string::)?String|&\s*(?:'\w+\s*)?str)\s*,?\s*>")


def string_errors(src):
    # 查找最外层逗号，避免把成功值 HashMap<K, String> 当成字符串错误。
    owner = ""
    for token in re.finditer(r"\b(?:fn|type)\s+(\w+)|\bResult\s*<", src):
        if token[1]:
            owner = token[1]
            continue
        if has_string_error(src, token.end()):
            yield owner, src.count("\n", 0, token.start()) + 1


def has_string_error(src, start):
    depth = 0
    for mark in re.compile(r"->|[<>()\[\],;{}]").finditer(src, start):
        if mark[0] == "->":
            continue
        if mark[0] in "([<":
            depth += 1
        elif mark[0] in ")]>":
            depth -= 1
        elif not depth and mark[0] == ",":
            error = UNTYPED.match(src, mark.end())
            if error:
                return True
            break
        if depth < 0 or mark[0] in ";{}":
            break
    return False


def missing_tests(output):
    lines = set(output.splitlines())
    return sorted(name for name in REQUIRED if f"test {name} ... ok" not in lines)


def check_history(owner, store):
    """在内存库运行真实建表语句，检查约束行为与两种查询的分页上限。"""
    import sqlite3
    from contextlib import closing

    owner = re.sub(r"//[^\n]*", "", owner)
    channel = re.search(r"mpsc::channel\(\s*(\d+)\s*\)", owner)
    if not channel or not 0 < int(channel[1]) <= 256 or "unbounded_channel" in owner:
        raise ValueError("history queue")
    schema = re.search(r'execute_batch\(\s*"([^"]+)"', store)
    queries = re.findall(r'"(SELECT seq,payload,task FROM events[^"]*)"', store)
    if not schema or len(queries) != 2:
        raise ValueError("history schema or page query missing")
    with closing(sqlite3.connect(":memory:")) as db:
        db.executescript(schema[1])
        if db.execute("PRAGMA max_page_count").fetchone()[0] > 16384:
            raise ValueError("history storage")
        check_history_rows(db, queries)


def check_history_rows(db, queries):
    import sqlite3

    insert = "INSERT INTO events(task,step,phase,payload) VALUES ('a',?,'parsed','{}')"
    db.executemany(insert, [(i,) for i in range(1, 41)])
    for invalid in (40, 42):
        try:
            db.execute(insert, (invalid,))
        except sqlite3.IntegrityError:
            continue
        raise ValueError("accepted duplicate or gap")
    for query in queries:
        args = {"1": 40, "2": "a"}
        rows = db.execute(query, args).fetchall()
        if [row[0] for row in rows] != list(range(39, 7, -1)):
            raise ValueError("history page order, cursor or limit")


def check_layout(width, height, rects):
    if not rects:
        raise ValueError("no controls")
    for left, top, right, bottom in rects:
        if not (0 <= left < right <= width and 0 <= top < bottom <= height):
            raise ValueError(f"outside client {width}x{height}: {left, top, right, bottom}")


# 只有整个函数等于单层查表时才免计匹配臂。字面量标记不是合法 Rust 标识符。
TABLE = re.compile(r"\s*match\s+(?:self(?:\s*\.\s*action)?|[a-z_]\w*)\s*\{(.*)\}\s*", re.S)
VARIANT = r"[A-Z]\w*\s*::\s*[A-Z]\w*(?:\s*\{\s*(?:\.\.\s*)?\})?"
READ_ID = (
    r"(?:crate\s*::\s*)?(?:assist_read\s*::\s*)?ReadKind\s*::\s*[A-Z]\w*\s*\.\s*capability\s*\(\s*\)"
)
VALUE = rf"(?:@LITERAL@|true|false|[0-9][0-9_]*|{READ_ID})"
TABLE_ARM = re.compile(rf"\s*{VARIANT}\s*=>\s*(?:\{{\s*{VALUE}\s*\}}\s*,?|{VALUE}\s*(?:,|$))")


def constant_table(body):
    table = TABLE.fullmatch(body)
    if not table:
        return False
    arms = table[1].strip()
    pos = 0
    while pos < len(arms):
        arm = TABLE_ARM.match(arms, pos)
        if not arm:
            return False
        pos = arm.end()
    return pos > 0


def branches(source, start):
    depth = 1
    for brace in re.finditer("[{}]", source[start:]):
        depth += 1 if brace[0] == "{" else -1
        if depth == 0:
            body = source[start : start + brace.start()]
            return 0 if constant_table(body) else len(BRANCH.findall(body))
    raise ValueError("unbalanced function body")


def is_split(path, raw, old, files):
    # 只给从同名父模块实际移出的代码抵扣，不能用其他文件删行冲抵。
    parent = Path(path).parent.as_posix() + ".rs"
    if path in old or parent not in old:
        return False

    def lines(text):
        return Counter(s.strip() for s in text.splitlines() if s.strip())

    removed = lines(old[parent]) - lines(files.get(parent, ""))
    moved = lines(raw)
    return (moved & removed).total() >= 0.90 * moved.total() > 0 and len(raw.splitlines()) < len(
        old[parent].splitlines()
    )


def collect_blocks(src, path, copies):
    lines = [
        (i, "".join(line.split()))
        for i, line in enumerate(src.splitlines(), 1)
        if re.search(r"\w", line.replace("@LITERAL@", ""))
    ]
    for i in range(len(lines) - BLOCK + 1):
        block = tuple(line for _, line in lines[i : i + BLOCK])
        copies[block].append(f"{path}:{lines[i][0]}")


def metrics(files, old):
    values = defaultdict(list)
    copies = defaultdict(list)
    for path, raw in files.items():
        size = len(raw.splitlines())
        if size > MAX_LINES and not is_split(path, raw, old, files):
            values["size", path].append((size, path))
        src = MASK.sub(
            lambda m: "\n" * m[0].count("\n") + (" " if m[0].startswith("/") else "@LITERAL@"), raw
        )
        for match in FUNCTION.finditer(src):
            count = branches(src, match.end())
            if count > MAX_BRANCHES:
                values["complexity", match[1]].append((count, path))
        for owner, line in string_errors(src):
            values["typed", owner].append((1, f"{path}:{line}"))
        collect_blocks(src, path, copies)
    for block, locations in copies.items():
        if len(locations) > 1:
            values["duplicate", block].append((len(locations), locations))
    return values


def violations(old, new):
    baseline = metrics(old, old)
    for key, entries in metrics(new, old).items():
        prior = sorted(baseline.get(key, []), reverse=True)
        for i, (value, path) in enumerate(sorted(entries, reverse=True)):
            if i >= len(prior) or value > prior[i][0]:
                label = key[1] if key[0] != "duplicate" else key[1][0]
                yield key[0], path, label, value


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT).decode()


def sources(base):
    spec = ":(glob)crates/*/src/**/*.rs"
    current = git("ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", spec)
    new = {
        p: (ROOT / p).read_text(encoding="utf8")
        for p in current.split("\0")
        if p and (ROOT / p).is_file()
    }
    old = new.copy()
    changed = git("diff", "--no-renames", "--name-only", "-z", base, "--", spec)
    tracked = set(git("ls-tree", "-rz", "--name-only", base, "--", "crates").split("\0"))
    for p in set(changed.split("\0")) | (new.keys() - tracked):
        if p and p in tracked:
            old[p] = git("show", f"{base}:{p}")
        else:
            old.pop(p, None)
    return old, new


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--base")
    group.add_argument("--layout", type=Path)
    args = parser.parse_args()
    if args.layout:
        data = json.loads(args.layout.read_text(encoding="utf-8-sig"))
        check_layout(data["width"], data["height"], data["rects"])
        return 0
    base = git("rev-parse", "--verify", "--end-of-options", args.base + "^{commit}").strip()
    old, new = sources(base)
    errors = list(violations(old, new))
    print(
        json.dumps(
            dict(base=base, head=git("rev-parse", "HEAD").strip(), files=len(new), violations=errors),
            ensure_ascii=False,
            indent=2,
        )
    )
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
