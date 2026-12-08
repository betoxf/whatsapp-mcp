"""Runs whatsapp.py's reads on a database and prints every call and its result
as JSON, so the Rust port (examples/parity.rs) can run the same calls and the
two can be compared. Reads only.

    PYTHONDONTWRITEBYTECODE=1 uv run --no-project --with requests --with pydantic-core \
        python crates/store/examples/parity.py path/to/messages.db > python.json
    cargo run -p wa-store --example parity -- path/to/messages.db python.json > rust.json

Both outputs hold message text: on a real database write them to a scratch
folder outside the repository, and delete them after comparing.
"""
import json
import os
import sqlite3
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
SERVER = os.path.join(HERE, "..", "..", "..", "..", "whatsapp-mcp-server")
sys.path.insert(0, os.path.abspath(SERVER))
import pydantic_core  # noqa: E402
import whatsapp  # noqa: E402


def calls(db: str) -> list:
    conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    q = lambda sql: [r for r in conn.execute(sql).fetchall()]  # noqa: E731
    tables = {r[0] for r in q("SELECT name FROM sqlite_master WHERE type = 'table'")}
    chats = [r[0] for r in q("SELECT jid FROM chats ORDER BY last_message_time DESC LIMIT 25")]
    msgs = q("SELECT id, chat_jid FROM messages ORDER BY rowid DESC LIMIT 25")
    senders = [r[0] for r in q("SELECT DISTINCT sender FROM messages WHERE sender IS NOT NULL LIMIT 25")]
    polls = q("SELECT DISTINCT poll_id, chat_jid FROM poll_options LIMIT 10") if "poll_options" in tables else []
    labels = [r[0] for r in q("SELECT name FROM labels LIMIT 3")] if "labels" in tables else []
    conn.close()

    out = [("list_chats", {}), ("list_chats", {"limit": 200}), ("list_chats", {"sort_by": "name", "limit": 50}),
           ("list_chats", {"query": "a"}), ("list_chats", {"groups_only": True}), ("list_chats", {"people_only": True}),
           ("list_chats", {"page": 1, "limit": 5}), ("list_chats", {"include_last_message": False})]
    for flag in ("archived", "muted", "unread"):
        out += [("list_chats", {flag: True, "limit": 50}), ("list_chats", {flag: False, "limit": 50})]
    out += [("list_chats", {"label": name}) for name in labels]
    out += [("list_messages", {}), ("list_messages", {"limit": 200}), ("list_messages", {"query": "a", "limit": 50}),
            ("list_messages", {"starred": True}), ("list_messages", {"after": "2026-12-08T09:00:00"}),
            ("list_messages", {"before": "2026-12-08", "limit": 50}),
            ("list_messages", {"after": "2026-12-08T17:30:00+09:00"}), ("list_messages", {"after": "yesterday"}),
            ("list_messages", {"include_context": True, "limit": 5, "context_before": 2, "context_after": 2}),
            ("list_mentions", {}), ("list_mentions", {"include_replies": False}),
            ("list_mentions", {"after": "2026-12-08T09:35:00+00:00"}), ("list_calls", {}),
            ("list_calls", {"after": "2026-01-01"}), ("search_contacts", {"query": "a"}),
            ("search_contacts", {"query": "1"}), ("search_contacts", {"query": "%"})]
    for j in chats:
        out += [("get_chat", {"chat_jid": j}), ("get_chat", {"chat_jid": j, "include_last_message": False}),
                ("get_contact_chats", {"jid": j}), ("get_last_interaction", {"jid": j}),
                ("list_messages", {"chat_jid": j, "limit": 50}),
                ("list_messages", {"chat_jid": j, "include_context": True, "limit": 3}),
                ("person_chats", {"chat_jid": j}), ("wait", {"chat_jid": j, "since": "2026-01-01 00:00:00+00:00"}),
                ("get_direct_chat_by_contact", {"sender_phone_number": j.split("@")[0]}),
                ("group_changes", {"group_jid": j})]
    for mid, chat in msgs:
        out += [("get_message_context", {"message_id": mid, "before": 3, "after": 3, "chat_jid": chat}),
                ("get_message_context", {"message_id": mid}), ("media_type_of", {"message_id": mid, "chat_jid": chat})]
    for s in senders:
        out += [("get_sender_name", {"sender_jid": s}), ("list_messages", {"sender_phone_number": s})]
    out += [("get_poll_results", {"message_id": p, "chat_jid": c}) for p, c in polls]
    return [{"fn": f, "args": a} for f, a in out]


def run(fn: str, args: dict):
    if fn == "wait":
        replies, mine = whatsapp.reply_status(args["chat_jid"], args["since"])
        # describe_wait adds reactions and votes to the replies: keep them as read
        read = json.loads(pydantic_core.to_json({"replies": replies, "mine": mine}, fallback=str))
        return {**read, "text": whatsapp.describe_wait(args["chat_jid"], replies, mine, 5.0)}
    if fn == "group_changes":
        whatsapp._bridge_get = lambda path, params=None: {"members": []}
        return whatsapp.get_group_info(args["group_jid"])["recent_changes"]
    return getattr(whatsapp, fn)(**args)


def main():
    db = sys.argv[1]
    whatsapp.MESSAGES_DB_PATH = db
    results = []
    for call in calls(db):
        try:
            result = run(call["fn"], call["args"])
            call["out"] = json.loads(pydantic_core.to_json(result, fallback=str))
        except (ValueError, RuntimeError) as e:
            call["out"] = {"error": f"{type(e).__name__}: {e}"}
        results.append(call)
    print(json.dumps(results, ensure_ascii=False, indent=1))


main()
