import sqlite3
import tempfile
import unittest
from pathlib import Path

from leakcheck import audit

ROWS = [  # flow, host, route, status, request, attempt, session
    ("tunnel", "nym-tunnel", "mixnet", None, 1, 1, 0),
    ("tunnel", "nym-tunnel", "mixnet", None, 2, 1, 2),
    ("rpc_read", "rpc.example", "mixnet", 200, 3, 1, 2),
    ("rpc_read", "rpc.example", "mixnet", None, 4, 1, 2),
    ("rpc_read", "rpc.example", "mixnet", 200, 4, 2, 5),
    ("rpc_read", "rpc.example", "blocked", None, 5, 1, 0),
]


class Audit(unittest.TestCase):
    def db(self, rows):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        path = Path(d.name) / "audit.db"
        db = sqlite3.connect(path)
        db.execute("CREATE TABLE flows (flow, host, route, status, request, attempt, session)")
        db.executemany("INSERT INTO flows VALUES (?, ?, ?, ?, ?, ?, ?)", rows)
        db.commit()
        db.close()
        return path

    def test_counts_sessions_that_came_up(self):
        self.assertEqual(audit.sessions(self.db(ROWS)), 2)

    def test_failed_start_is_not_a_session(self):
        self.assertEqual(audit.sessions(self.db(ROWS[:1])), 0)

    def test_empty_log(self):
        self.assertEqual(audit.sessions(self.db([])), 0)

    def test_retry_is_one_request_and_blocked_is_left_out(self):
        rows = audit.mixnet_rows(audit.requests(self.db(ROWS)))
        self.assertEqual(len(rows), 1)
        self.assertEqual([rows[0][k] for k in ("requests", "answered_200", "first_attempts", "first_attempts_200")],
                         [2, 2, 2, 1])


if __name__ == "__main__":
    unittest.main()
