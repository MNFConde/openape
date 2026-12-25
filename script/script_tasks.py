#!/usr/bin/env python3
"""M9-03.15 固定任务集：工具可靠性验证与生成成本台账。

两件事，分开做，别混：

* `verify` 只跑**工具本身**——把 `fixtures/script-tasks/` 里的脚本喂给
  `openape script check --raw-json` 与 `openape script verify`，看诊断是否与
  任务清单登记的判定一致。它衡量的是工具的诊断是否准、是否定位到行、是否给
  出稳定码，与任何 AI 模型无关。
* `cost` 读独立验证者记录的生成成本台账（轮次、耗时、调用次数、声明成功率），
  汇总结论。样本不足时只打印样本数，不下结论。

用法：
    python3 script/script_tasks.py verify --openape target/debug/openape
    python3 script/script_tasks.py cost --ledger tmp/script-tasks/ledger.json
"""

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TASKS = ROOT / "fixtures" / "script-tasks" / "tasks.json"
BASE = TASKS.parent


def load_tasks():
    return json.loads(TASKS.read_text(encoding="utf-8"))


def script_path(task, workdir):
    if "file" in task:
        return BASE / task["file"]
    derive = task["derive"]
    text = (BASE / derive["from"]).read_text(encoding="utf-8")
    old, new = derive["replace"]
    if old not in text:
        raise RuntimeError(f"{task['id']}：派生替换的锚点找不到：{old}")
    out = workdir / f"{task['id']}.lua"
    out.write_text(text.replace(old, new), encoding="utf-8")
    return out


def run_tool(openape, kind, path):
    if kind == "check":
        done = subprocess.run(
            [str(openape), "script", "check", "--raw-json", str(path)],
            cwd=ROOT, text=True, capture_output=True, timeout=120,
        )
        payload = json.loads(done.stdout.strip().splitlines()[-1])
        if payload.get("ok"):
            return {"ok": True}
        error = payload["error"]
        location = error.get("location") or {}
        return {
            "ok": False,
            "phase": error["phase"],
            "code": error["code"],
            "line": location.get("line"),
        }
    done = subprocess.run(
        [str(openape), "script", "verify", str(path)],
        cwd=ROOT, text=True, capture_output=True, timeout=120,
    )
    payload = json.loads(done.stdout.strip().splitlines()[-1])
    if payload.get("ok"):
        return {"ok": True}
    cases = [item["case"] for item in payload.get("divergences", [])]
    return {"ok": False, "cases": cases, "cases_text": " ".join(cases)}


def matches(expect, actual):
    if expect.get("ok") != actual.get("ok"):
        return False, f"ok 期望 {expect.get('ok')} 实测 {actual.get('ok')}"
    if expect.get("ok"):
        return True, ""
    for field in ("phase", "code", "line"):
        if field in expect and expect[field] != actual.get(field):
            return False, f"{field} 期望 {expect[field]} 实测 {actual.get(field)}"
    if "case" in expect:
        cases = actual.get("cases", [])
        if expect["case"] not in cases:
            return False, f"偏差用例里没有 {expect['case']}：{cases}"
    return True, ""


def cmd_verify(args):
    openape = Path(args.openape)
    spec = load_tasks()
    failures = 0
    with tempfile.TemporaryDirectory() as tmp:
        workdir = Path(tmp)
        for task in spec["tasks"]:
            path = script_path(task, workdir)
            actual = run_tool(openape, task["kind"], path)
            ok, detail = matches(task["expect"], actual)
            print(f"{'通过' if ok else '不符'} {task['id']:22s} {detail}")
            if not ok:
                failures += 1
    total = len(spec["tasks"])
    print(f"\n工具判定一致 {total - failures}/{total}")
    return 1 if failures else 0


def cmd_cost(args):
    ledger = Path(args.ledger)
    if not ledger.exists():
        print(f"没有台账 {ledger}：独立验证者跑完任务集后把每条的 "
              f"model/task/rounds/milliseconds/calls/success 记进去再跑本命令。")
        return 0
    entries = json.loads(ledger.read_text(encoding="utf-8"))
    rows = entries.get("entries", entries if isinstance(entries, list) else [])
    if not rows:
        print("台账为空，样本不足，不下结论。")
        return 0
    tasks = {task["id"] for task in load_tasks()["tasks"]}
    covered = {row.get("task") for row in rows}
    success = sum(1 for row in rows if row.get("success"))
    rounds = sum(int(row.get("rounds", 0)) for row in rows)
    millis = sum(int(row.get("milliseconds", 0)) for row in rows)
    calls = sum(int(row.get("calls", 0)) for row in rows)
    models = sorted({str(row.get("model")) for row in rows})
    print(f"样本 {len(rows)} 条，覆盖任务 {len(covered & tasks)}/{len(tasks)}")
    print(f"声明成功率 {success}/{len(rows)} = {success / len(rows):.1%}")
    print(f"生成成本合计：轮次 {rounds}，耗时 {millis} 毫秒，工具调用 {calls} 次")
    print(f"模型：{', '.join(models)}")
    if len(rows) < len(tasks):
        print("样本不足（未覆盖全部任务），按 M9-03.15 不下结论。")
    return 0


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="cmd", required=True)
    verify = sub.add_parser("verify")
    verify.add_argument("--openape", default="target/debug/openape")
    verify.set_defaults(func=cmd_verify)
    cost = sub.add_parser("cost")
    cost.add_argument("--ledger", default="tmp/script-tasks/ledger.json")
    cost.set_defaults(func=cmd_cost)
    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
