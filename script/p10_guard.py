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
    "registered_actions_and_visible_queries_match_approved_fixtures",
    "history::tests::admitted_trace_closes_once_even_with_late_children",
    "history::tests::disconnected_observer_cannot_release_quarantine_after_audit_failure",
    "history::tests::malformed_and_unknown_execution_headers_never_become_success_or_public_text",
    "history::tests::stalled_observer_cannot_delay_a_control_result_or_change_its_terminal",
    "interaction::quarantine::tests::review_marker_distinguishes_unrestored_from_interrupted_on_restart",
    "service::calibration::phase_tests::abandoned_and_unjournaled_batches_remain_quarantined",
    "service::target::tests::invalid_physical_inputs_and_expired_leases_send_no_udp_commands",
    "pages::explicit_set_page_refusal_leaves_the_verified_page_and_write_permission_intact",
    "assist::dispatch::tests::approval_is_single_use_and_cannot_cross_identical_requests_or_restart",
    "assist::dispatch::tests::pause_denial_takeover_and_restart_never_grant_or_resume",
    "assist::dispatch::tests::missing_delivery_receipt_never_confirms_the_displayed_success",
    "assist::completion::tests::structured_outcomes_override_words_and_preserve_unrestored_state",
    "tests::lag_and_disconnect_leave_every_committed_step_pageable",
    "tests::missing_step_does_not_publish_a_false_terminal",
    "timeline::tests::interleaving_old_ids_and_page_boundaries_do_not_create_false_gaps",
    "timeline::tests::corrupt_timing_gaps_and_late_steps_are_never_counted_as_successful_durations",
    "approval_input::tests::both_entry_points_reject_invalid_scalar_or_channel_before_approval",
    "approval::tests::presentation_cannot_change_confirmation_or_recovery",
    "abi_one_keeps_computation_but_never_dispatches_host_commands",
    "unhandled_host_call_never_commits_candidate_state_or_intents",
    "interaction::recovery_tests::exclusive_session_checks_every_rpc_before_dispatch",
    "interaction::recovery_tests::every_rpc_has_an_explicit_policy",
    "invalid_raw_hex_on_either_side_never_connects_to_approval",
    "inline_dataset_examples_and_byte_limits_reach_offline_approval",
    "legacy_package_and_both_mf4_generations_survive_archiving",
    "speed_projection_keeps_values_units_and_chart_geometry",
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
    "desktop_queries_match_approved_stdio_results_errors_permissions_and_audit",
    "local_session_tools_match_cli_results_permissions_and_redacted_log",
    "local_script_failures_match_cli_diagnostics_and_session_outcomes",
    "mcp_session_log_is_bounded",
    "v1_project_upgrades_without_accepting_corrupt_dependency",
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
    lines = Counter(output.splitlines())
    return sorted(name for name in REQUIRED if lines[f"test {name} ... ok"] != 1
                  or any(lines[f"test {name} ... {state}"] for state in ("FAILED", "ignored")))


def check_history(owner, store):
    """在内存库运行真实建表语句，检查约束行为与两种查询的分页上限。"""
    import sqlite3
    from contextlib import closing

    owner = MASK.sub(" ", owner)
    channel = re.search(r"mpsc::channel\(\s*(\d+)\s*\)", owner)
    if not channel or not 0 < int(channel[1]) <= 256 or "unbounded_channel" in owner:
        raise ValueError("history queue")
    store = MASK.sub(lambda m: " " if m[0].startswith("/") else m[0], store)
    schema = re.search(r'execute_batch\(\s*"([^"]+)"', store)
    queries = re.findall(r'"(\s*SELECT\s+seq\s*,\s*payload\s*,\s*task\s+FROM\s+events\b[^"]*)"',
                         store, re.I)
    if not schema or len(queries) != 2:
        raise ValueError("history schema or page query missing")
    try:
        with closing(sqlite3.connect(":memory:")) as db:
            db.executescript(schema[1])
            if db.execute("PRAGMA max_page_count").fetchone()[0] > 16384:
                raise ValueError("history storage")
            check_history_rows(db, queries)
    except sqlite3.Error as error:
        raise ValueError("history SQL execution failed") from error


def check_history_rows(db, queries):
    import sqlite3

    insert = "INSERT INTO events(task,step,phase,payload) VALUES (?,?,?,?)"

    def must_reject(task, step):
        try:
            db.execute(insert, (task, step, "parsed", "{}"))
        except sqlite3.IntegrityError:
            return
        raise ValueError("accepted duplicate, gap or post-terminal step")

    # 两个交织任务使漏掉过滤条件、错误任务和重复使用同一查询都能被实际结果检出。
    events = []
    for i in range(1, 41):
        for task in ("a", "b"):
            payload = f"{task}-{i}"
            row = db.execute(insert, (task, i, "parsed", payload))
            events.append((row.lastrowid, payload, task))
    for invalid in (40, 42):
        must_reject("a", invalid)
    for phase in ("done", "failed", "denied", "unknown"):
        db.execute(insert, (phase, 1, phase, "{}"))
        must_reject(phase, 2)
    for end in (80, 45, 2, 1):
        rows = [row for row in reversed(events) if row[0] < end]
        for task in ("a", "b", "absent"):
            expected = [rows[:32], [row for row in rows if row[2] == task][:32]]
            actual = [db.execute(sql, {"1": end, "2": task}).fetchall() for sql in queries]
            if actual != expected:
                raise ValueError("history task filter, page order, cursor or limit")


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


def function_body(source, start):
    depth = 1
    for brace in re.finditer("[{}]", source[start:]):
        depth += 1 if brace[0] == "{" else -1
        if depth == 0:
            return source[start : start + brace.start()]
    raise ValueError("unbalanced function body")


def is_split(path, raw, old, files, budgets):
    # 只给从同名父模块实际移出的代码抵扣，不能用其他文件删行冲抵。
    parent = Path(path).parent.as_posix() + ".rs"
    if path in old or parent not in old:
        return False

    def lines(text):
        return Counter(s.strip() for s in text.splitlines() if s.strip())

    if parent not in budgets:
        budgets[parent] = lines(old[parent]) - lines(files.get(parent, ""))
    moved = lines(raw)
    available = budgets[parent] & moved
    if not (available.total() >= 0.90 * moved.total() > 0
            and len(raw.splitlines()) < len(old[parent].splitlines())):
        return False
    budgets[parent] -= available
    return True


def collect_blocks(src, path, copies):
    lines = [
        (i, "".join(line.split()))
        for i, line in enumerate(src.splitlines(), 1)
        if re.search(r"\w", line.replace("@LITERAL@", ""))
    ]
    # 保存归一化行下标，重叠窗口的覆盖范围只计一次。
    for i in range(len(lines) - BLOCK + 1):
        block = tuple(line for _, line in lines[i : i + BLOCK])
        copies[block].append((path, i, lines[i][0]))
    return len(lines)


def scan(files, old):
    values = defaultdict(list)
    copies = defaultdict(list)
    functions = defaultdict(list)
    summary = dict(code_lines=0, duplicate_lines=0, functions=0, branches=0,
                   max_branches=0, over_limit=0, excess_branches=0)
    # 纯改名按内容一对一抵扣。旧路径仍存在或新增第二份时不能重复使用额度。
    removed = defaultdict(list)
    for path in sorted(old.keys() - files.keys()):
        removed[old[path]].append(path)
    budgets = {}
    relocated = set()
    for path in sorted(files.keys() - old.keys()):
        raw = files[path]
        if len(raw.splitlines()) > MAX_LINES and removed.get(raw):
            relocated.add(path)
            budgets[removed[raw].pop()] = Counter()
    for path, raw in sorted(files.items()):
        size = len(raw.splitlines())
        if size > MAX_LINES and path not in relocated and not is_split(path, raw, old, files, budgets):
            values["size", path].append((size, path))
        src = MASK.sub(
            lambda m: "\n" * m[0].count("\n") + (" " if m[0].startswith("/") else "@LITERAL@"), raw
        )
        for match in FUNCTION.finditer(src):
            body = function_body(src, match.end())
            count = 0 if constant_table(body) else len(BRANCH.findall(body))
            summary["functions"] += 1
            summary["branches"] += count
            summary["max_branches"] = max(summary["max_branches"], count)
            if count > MAX_BRANCHES:
                summary["over_limit"] += 1
                summary["excess_branches"] += count - MAX_BRANCHES
            # 保留阈值内函数的位置，避免已降到阈值内的同名函数替另一处增长抵扣。
            functions[match[1]].append((count, path, " ".join(body.split())))
        for owner, line in string_errors(src):
            values["typed", owner].append((1, f"{path}:{line}"))
        summary["code_lines"] += collect_blocks(src, path, copies)
    covered = defaultdict(set)
    for block, locations in copies.items():
        if len(locations) > 1:
            places = []
            for path, offset, line in locations:
                covered[path].update(range(offset, offset + BLOCK))
                places.append(f"{path}:{line}")
            values["duplicate", block].append((len(locations), places))
    summary["duplicate_lines"] = sum(map(len, covered.values()))
    summary["duplicate_rate"] = summary["duplicate_lines"] / max(1, summary["code_lines"])
    return values, functions, summary


def unmatched(entries, other):
    # 先去除原地未动项，剩下按函数体一对一抵扣跨文件移动。
    moved = Counter((count, body) for count, _, body in other.elements())
    result = defaultdict(list)
    for count, path, body in entries.elements():
        if moved[count, body]:
            moved[count, body] -= 1
        else:
            result[path].append(count)
    return result


def complexity_growth(old, new):
    # 先抵扣同名同体的搬迁，再优先对比同路径。不能用另一模块同名函数的下降
    # 掩盖原地增长。剩余同名函数沿用按分支数降序一对一比较的门禁。
    for name, entries in new.items():
        if all(count <= MAX_BRANCHES for count, _, _ in entries):
            continue
        prior = Counter(old.get(name, ()))
        current = Counter(entries)
        common = prior & current
        prior -= common
        current -= common
        before = unmatched(prior, current)
        after = unmatched(current, prior)
        for path in sorted(before.keys() & after.keys()):
            before[path].sort()
            after[path].sort()
            while before[path] and after[path]:
                count = after[path].pop()
                if count > max(MAX_BRANCHES, before[path].pop()):
                    yield "complexity", path, name, count
        remaining = sorted(count for counts in before.values() for count in counts)
        pending = sorted((count, p) for p, counts in after.items() for count in counts)
        for count, path in reversed(pending):
            if count <= MAX_BRANCHES:
                break
            if not remaining or count > remaining.pop():
                yield "complexity", path, name, count


def compare(old, new):
    baseline, prior_functions, before = scan(old, old)
    values, functions, after = scan(new, old)
    errors = list(complexity_growth(prior_functions, functions))
    for key, entries in values.items():
        prior = sorted(baseline.get(key, []), reverse=True)
        for i, (value, path) in enumerate(sorted(entries, reverse=True)):
            if i >= len(prior) or value > prior[i][0]:
                label = key[1] if key[0] != "duplicate" else key[1][0]
                errors.append((key[0], path, label, value))
    # 仅删除不重复的旧代码会缩小分母，不应单独阻塞拆分。
    if (after["duplicate_lines"] > before["duplicate_lines"]
            and after["duplicate_lines"] * max(before["code_lines"], 1)
            > before["duplicate_lines"] * after["code_lines"]):
        errors.append(("duplicate_rate", "crates", before["duplicate_rate"], after["duplicate_rate"]))
    delta = {key: after[key] - before[key] for key in before}
    return {"before": before, "after": after, "delta": delta, "violations": errors}


def violations(old, new):
    yield from compare(old, new)["violations"]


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
    report = compare(old, new)
    print(
        json.dumps(
            dict(base=base, head=git("rev-parse", "HEAD").strip(), files=len(new), **report),
            ensure_ascii=False,
            indent=2,
        )
    )
    return int(bool(report["violations"]))


if __name__ == "__main__":
    sys.exit(main())
