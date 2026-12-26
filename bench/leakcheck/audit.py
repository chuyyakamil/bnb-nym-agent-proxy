"""Reads the proxy's audit database. /api/flows returns only the newest rows."""
import sqlite3


def query(path, sql):
    db = sqlite3.connect("file:%s?mode=ro" % path, uri=True)
    try:
        return db.execute(sql).fetchall()
    finally:
        db.close()


def requests(path):
    """(flow, host, route, requests, answered 200, first attempts, first attempts answered 200)"""
    return query(path, "SELECT flow, host, route, COUNT(DISTINCT request), "
                       "COUNT(DISTINCT CASE WHEN status = 200 THEN request END), "
                       "SUM(attempt = 1), SUM(attempt = 1 AND status = 200) FROM flows "
                       "WHERE flow != 'tunnel' GROUP BY 1, 2, 3 ORDER BY 1, 2, 3")


def sessions(path):
    """Tunnel sessions that came up. Failed starts and refused requests are logged as session 0."""
    return query(path, "SELECT COUNT(DISTINCT session) FROM flows WHERE session > 0")[0][0]


def mixnet_rows(rows):
    return [{"flow": flow, "destination": host, "route": "mixnet", "exception_reason": None, "requests": n,
             "answered_200": ok or 0, "first_attempts": first or 0, "first_attempts_200": first_ok or 0}
            for flow, host, route, n, ok, first, first_ok in rows if route == "mixnet"]
