"""diagnostics.redact 的纯标准库测试。"""

from __future__ import annotations

import copy
import json
import unittest

import diagnostics


ORIGINAL = "a" * 64
CHANGED = "b" * 64
OTHER = "c" * 64

SECRETS = (
    "secret-instance-id",
    "secret-config-toml",
    "secret-message",
    "secret-next-action",
    "secret-source-id",
    "secret-origin",
)


def receipts() -> list[dict[str, object]]:
    return [
        {
            "request_id": 1,
            "status": "ok",
            "result": {
                "instance_id": SECRETS[0],
                "versions": [1],
            },
        },
        {
            "request_id": 2,
            "status": "ok",
            "result": {
                "config_revision": 0,
                "digest": ORIGINAL,
                "source_id": SECRETS[4],
                "toml": SECRETS[1],
            },
        },
        {
            "request_id": 3,
            "status": "ok",
            "result": {
                "digest": ORIGINAL,
                "message": SECRETS[2],
                "origins": [SECRETS[5]],
                "valid": True,
            },
        },
        {
            "request_id": 4,
            "status": "error",
            "code": "probe_unavailable",
            "message": SECRETS[2],
            "next_action": SECRETS[3],
            "result": {
                "message": SECRETS[2],
                "ok": False,
            },
        },
        {
            "request_id": 5,
            "status": "ok",
            "result": {
                "committed": True,
                "config": {
                    "config_revision": 1,
                    "digest": CHANGED,
                    "toml": SECRETS[1],
                },
                "digest": CHANGED,
                "message": SECRETS[2],
                "next_action": SECRETS[3],
                "operation_id": "demo-apply",
                "revision": 1,
            },
        },
        {
            "request_id": 6,
            "status": "ok",
            "result": {
                "config_revision": 1,
                "digest": CHANGED,
                "source_id": SECRETS[4],
                "toml": SECRETS[1],
            },
        },
        {
            "request_id": 7,
            "status": "ok",
            "result": {
                "committed": True,
                "config": {
                    "config_revision": 2,
                    "digest": ORIGINAL,
                    "toml": SECRETS[1],
                },
                "digest": ORIGINAL,
                "message": SECRETS[2],
                "next_action": SECRETS[3],
                "operation_id": "demo-restore",
                "revision": 2,
            },
        },
        {
            "request_id": 8,
            "status": "ok",
            "result": {
                "config_revision": 2,
                "digest": ORIGINAL,
                "source_id": SECRETS[4],
                "toml": SECRETS[1],
            },
        },
        {
            "request_id": 9,
            "status": "ok",
            "result": "exit",
        },
    ]


class RedactTests(unittest.TestCase):
    def test_returns_whitelisted_summary_without_sensitive_fields(self):
        report = diagnostics.redact(receipts())

        self.assertEqual(
            report,
            {
                "request_ids": list(range(1, 10)),
                "revisions": [0, 1, 2],
                "probe": "probe_unavailable",
                "restored": True,
            },
        )
        encoded = json.dumps(report, ensure_ascii=False)
        for secret in SECRETS:
            self.assertNotIn(secret, encoded)

    def test_rejects_wrong_request_id(self):
        rows = receipts()
        rows[4]["request_id"] = 6
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_wrong_probe_code(self):
        rows = receipts()
        rows[3]["code"] = "probe_ok"
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_rollback_digest_mismatch(self):
        rows = receipts()
        rollback = rows[6]["result"]
        self.assertIsInstance(rollback, dict)
        rollback["digest"] = OTHER
        rollback["config"]["digest"] = OTHER
        rows[7]["result"]["digest"] = OTHER
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_uncommitted_apply(self):
        rows = receipts()
        rows[4]["result"]["committed"] = False
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)

    def test_rejects_missing_exit(self):
        rows = copy.deepcopy(receipts())
        rows.pop()
        with self.assertRaises(ValueError):
            diagnostics.redact(rows)


if __name__ == "__main__":
    unittest.main()
