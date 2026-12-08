import sqlite3
from datetime import datetime, timezone
from dataclasses import dataclass
from typing import Optional, List, Tuple
import os.path
import sys
import requests
import json

MESSAGES_DB_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'whatsapp-bridge', 'store', 'messages.db')
# 127.0.0.1, not localhost: localhost may try ::1 first, where another local
# program could listen and collect the token
BRIDGE_PORT = int(os.environ.get('WHATSAPP_BRIDGE_PORT', '8080'))
WHATSAPP_API_BASE_URL = f"http://127.0.0.1:{BRIDGE_PORT}/api"
MAX_LIMIT = 200  # most messages or chats one call returns


def _log(*args) -> None:
    """Log to stderr: stdout carries the MCP protocol."""
    print(*args, file=sys.stderr)


def _like(text: str) -> str:
    """Escape LIKE wildcards so a search for '%' or '_' matches those characters."""
    return text.replace('\\', '\\\\').replace('%', '\\%').replace('_', '\\_')


def _clamp(limit: int, page: int) -> Tuple[int, int]:
    return max(1, min(int(limit), MAX_LIMIT)), max(0, int(page))


def _one_line(text: Optional[str]) -> str:
    """Show line breaks as \\n so message text cannot fake a new transcript line."""
    if not text:
        return text or ""
    return text.replace('\r', '\\r').replace('\n', '\\n')


def _db_time(value: str, name: str) -> str:
    """An ISO-8601 time written the way the bridge stores times: UTC text.

    A time with no zone is taken as this computer's local time."""
    try:
        dt = datetime.fromisoformat(value)
    except ValueError:
        raise ValueError(f"Invalid date format for '{name}': {value}. Please use ISO-8601 format.")
    if dt.tzinfo is None:
        dt = dt.astimezone()
    return dt.astimezone(timezone.utc).strftime('%Y-%m-%d %H:%M:%S+00:00')


def _local_time(value: Optional[str]) -> Optional[datetime]:
    """A stored time in this computer's time zone."""
    if not value:
        return None
    try:
        dt = datetime.fromisoformat(value)
    except ValueError:
        return None
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    return dt.astimezone()


def _sender_ids(value: str) -> Tuple[str, str]:
    """A sender as the bridge stores it now (the number) and as older versions did (a whole JID)."""
    value = value.strip().lstrip('+')
    return value.split('@')[0], value if '@' in value else value + '@s.whatsapp.net'


TOKEN_PATH = os.path.join(os.path.dirname(MESSAGES_DB_PATH), '.bridge-token')


def _bridge_headers() -> dict:
    """The bridge refuses API calls without its token (store/.bridge-token)."""
    token = os.environ.get('WHATSAPP_BRIDGE_TOKEN', '').strip()
    if not token:
        try:
            with open(TOKEN_PATH) as f:
                token = f.read().strip()
        except OSError:
            token = ''
    return {'Authorization': f'Bearer {token}'} if token else {}

@dataclass
class Message:
    timestamp: datetime
    sender: str
    content: str
    is_from_me: bool
    chat_jid: str
    id: str
    chat_name: Optional[str] = None
    media_type: Optional[str] = None
    is_edited: bool = False
    is_deleted: bool = False
    # Your messages: when they were delivered, read and played (None = no receipt yet)
    delivered_at: Optional[datetime] = None
    read_at: Optional[datetime] = None
    played_at: Optional[datetime] = None
    # Their messages: tags you, tags without names (likely everyone), replies to you
    mentions_me: bool = False
    non_jid_mentions: int = 0
    quotes_me: bool = False
    filename: Optional[str] = None
    media_seconds: int = 0  # voice notes, audio and video; 0 when not known
    is_voice_note: bool = False
    starred: bool = False
    forwarded_score: int = 0
    view_once: bool = False
    undecryptable: Optional[str] = None
    reactions: Optional[str] = None  # filled by format_messages_list
    votes: Optional[str] = None

@dataclass
class Chat:
    jid: str
    name: Optional[str]
    last_message_time: Optional[datetime]
    last_message: Optional[str] = None
    last_sender: Optional[str] = None
    last_is_from_me: Optional[bool] = None
    # None until the bridge has read the chat's settings from WhatsApp
    muted: Optional[bool] = None
    muted_until: Optional[str] = None  # "forever" or a local time
    archived: Optional[bool] = None
    pinned: Optional[bool] = None
    unread_count: Optional[int] = None  # messages since you last read it (counted from when tracking began)
    marked_unread: Optional[bool] = None
    disappearing_seconds: Optional[int] = None
    labels: Optional[str] = None

    @property
    def is_group(self) -> bool:
        """Determine if chat is a group based on JID pattern."""
        return self.jid.endswith("@g.us")

@dataclass
class Contact:
    phone_number: str
    name: Optional[str]
    jid: str

@dataclass
class MessageContext:
    message: Message
    before: List[Message]
    after: List[Message]


def _message_columns(cursor) -> str:
    """The columns every message query reads, from messages m joined to chats c.

    A database the bridge has not updated yet has no edit/delete columns."""
    cursor.execute("PRAGMA table_info(messages)")
    have = {row[1] for row in cursor.fetchall()}
    flags = "m.is_edited, m.is_deleted" if {"is_edited", "is_deleted"} <= have else "0, 0"
    attention = ("m.delivered_at, m.read_at, m.played_at, m.mentions_me, m.non_jid_mentions, m.quotes_me"
                 if "read_at" in have else "NULL, NULL, NULL, 0, 0, 0")
    length = "m.media_seconds, m.is_voice_note" if "media_seconds" in have else "0, 0"
    filename = "m.filename" if "filename" in have else "NULL"
    more = ("m.starred, m.forwarded_score, m.view_once, m.undecryptable"
            if "starred" in have else "0, 0, 0, NULL")
    return (f"m.timestamp, m.sender, c.name, m.content, m.is_from_me, c.jid, m.id, m.media_type, {flags}, m.rowid, "
            f"{attention}, {filename}, {length}, {more}")


def _message(row) -> Message:
    return Message(
        timestamp=_local_time(row[0]),
        sender=row[1],
        chat_name=row[2],
        content=row[3],
        is_from_me=bool(row[4]),
        chat_jid=row[5],
        id=row[6],
        media_type=row[7],
        is_edited=bool(row[8]),
        is_deleted=bool(row[9]),
        delivered_at=_local_time(row[11]),
        read_at=_local_time(row[12]),
        played_at=_local_time(row[13]),
        mentions_me=bool(row[14]),
        non_jid_mentions=row[15] or 0,
        quotes_me=bool(row[16]),
        filename=row[17],
        media_seconds=row[18] or 0,
        is_voice_note=bool(row[19]),
        starred=bool(row[20]),
        forwarded_score=row[21] or 0,
        view_once=bool(row[22]),
        undecryptable=row[23],
    )


# The newest message of chat c, one row per chat even when two share a second
LAST_MESSAGE_JOIN = """
    LEFT JOIN messages m ON m.rowid = (
        SELECT rowid FROM messages WHERE chat_jid = c.jid ORDER BY timestamp DESC, rowid DESC LIMIT 1
    )
"""
CHAT_COLUMNS = "c.jid, c.name, c.last_message_time, m.content, m.sender, m.is_from_me"


def _has_column(cursor, table: str, column: str) -> bool:
    cursor.execute(f"PRAGMA table_info({table})")
    return any(row[1] == column for row in cursor.fetchall())


def _chat_columns(cursor, last_message: bool = True) -> str:
    """CHAT_COLUMNS plus mute, archive and pin, where the bridge has them (user_version 4)."""
    base = CHAT_COLUMNS if last_message else "c.jid, c.name, c.last_message_time, NULL, NULL, NULL"
    state = "c.muted_until, c.archived, c.pinned" if _has_column(cursor, "chats", "muted_until") else "NULL, NULL, NULL"
    if _has_column(cursor, "chats", "read_until"):
        more = f"""({UNREAD_COUNT}), c.marked_unread, c.disappearing_seconds,
            (SELECT group_concat(l.name, ', ') FROM chat_labels cl JOIN labels l ON l.id = cl.label_id AND l.deleted = 0
             WHERE cl.chat_jid = c.jid)"""
    else:
        more = "NULL, NULL, NULL, NULL"
    return f"{base}, {state}, {more}"


# Messages from them since you last read the chat; before tracking began counts as read
UNREAD_COUNT = """SELECT count(*) FROM messages u WHERE u.chat_jid = c.jid AND u.is_from_me = 0
    AND u.timestamp > max(COALESCE(c.read_until, ''), (SELECT value FROM meta WHERE key = 'unread_since'))"""


def _now_db() -> str:
    return datetime.now(timezone.utc).strftime('%Y-%m-%d %H:%M:%S+00:00')


# Muted now: forever, or until a time still ahead. NULL (not read yet) is neither.
MUTED_NOW = "(c.muted_until = 'forever' OR c.muted_until > ?)"
NOT_MUTED_NOW = "(c.muted_until = '' OR (c.muted_until != 'forever' AND c.muted_until <= ?))"


def _chat(row) -> Chat:
    chat = Chat(
        jid=row[0],
        name=row[1],
        last_message_time=_local_time(row[2]),
        last_message=row[3],
        last_sender=row[4],
        last_is_from_me=None if row[5] is None else bool(row[5]),
    )
    if len(row) > 6:
        muted_until, archived, pinned = row[6], row[7], row[8]
        if muted_until is not None:
            if muted_until == "forever":
                chat.muted, chat.muted_until = True, "forever"
            elif muted_until and muted_until > _now_db():
                chat.muted = True
                chat.muted_until = f"{_local_time(muted_until):%Y-%m-%d %H:%M}"
            else:
                chat.muted = False
        chat.archived = None if archived is None else bool(archived)
        chat.pinned = None if pinned is None else bool(pinned)
    if len(row) > 9 and row[9] is not None:
        chat.unread_count, chat.marked_unread = row[9], bool(row[10])
        chat.disappearing_seconds, chat.labels = row[11], row[12]
    return chat


def _has_contacts(cursor) -> bool:
    """Bridges older than the contacts table (user_version 3) don't have it."""
    cursor.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'contacts'")
    return cursor.fetchone() is not None


def _contact_label(cursor, sender: str) -> Optional[str]:
    """The sender's name from the address book, WhatsApp Business or their own
    profile, with the phone number so two people with the same name stay apart.
    Profile names anyone can choose start with ~, like in WhatsApp."""
    user = sender.split('@')[0]
    # Senders are stored as a bare number, which may be a phone number or a private ID
    jids = (sender,) if '@' in sender else (user + '@lid', user + '@s.whatsapp.net')
    cursor.execute(
        f"SELECT phone, name, source FROM contacts WHERE jid IN ({','.join('?' * len(jids))})", jids)
    people = set(cursor.fetchall())
    if not people:
        return None
    if len(people) > 1:  # the number means different people as a phone number and as a private ID
        return user
    phone, name, source = people.pop()
    return f"{'~' if source == 'push' else ''}{name} ({phone or user})"


def get_sender_name(sender_jid: str) -> str:
    try:
        conn = sqlite3.connect(MESSAGES_DB_PATH)
        cursor = conn.cursor()

        if _has_contacts(cursor):
            label = _contact_label(cursor, sender_jid)
            if label:
                return label

        # First try matching by exact JID
        cursor.execute("""
            SELECT name
            FROM chats
            WHERE jid = ?
            LIMIT 1
        """, (sender_jid,))

        result = cursor.fetchone()

        # If no result, try looking for the number within JIDs
        if not result:
            # Extract the phone number part if it's a JID
            if '@' in sender_jid:
                phone_part = sender_jid.split('@')[0]
            else:
                phone_part = sender_jid

            cursor.execute("""
                SELECT name
                FROM chats
                WHERE jid LIKE ? ESCAPE '\\' AND jid NOT LIKE '%@g.us'
                LIMIT 1
            """, (f"{_like(phone_part)}@%",))

            result = cursor.fetchone()

        if result and result[0]:
            return result[0]
        else:
            return sender_jid

    except sqlite3.Error as e:
        _log(f"Database error while getting sender name: {e}")
        return sender_jid
    finally:
        if 'conn' in locals():
            conn.close()

def format_message(message: Message, show_chat_info: bool = True) -> None:
    """Print a single message with consistent formatting."""
    output = ""
    when = f"{message.timestamp:%Y-%m-%d %H:%M:%S}" if message.timestamp else "unknown time"

    if show_chat_info and message.chat_name:
        output += f"[{when}] Chat: {_one_line(message.chat_name)} "
    else:
        output += f"[{when}] "

    # Every message shows its ID, so it can be passed to get_message_context
    # or download_media
    if message.media_type:
        content_prefix = f"[{_media_label(message)} - Message ID: {message.id} - Chat JID: {message.chat_jid}] "
    else:
        content_prefix = f"[Message ID: {message.id}] "

    if message.is_deleted:
        body = "(deleted)"
    elif message.undecryptable:
        body = f"(this computer did not get this message: {message.undecryptable}; it may be readable on the phone)"
    else:
        body = _one_line(message.content)
        if message.is_edited:
            body += " (edited)"
    body += _marks(message)

    try:
        sender_name = get_sender_name(message.sender) if not message.is_from_me else "Me"
        output += f"From: {_one_line(sender_name)}: {content_prefix}{body}\n"
    except Exception as e:
        _log(f"Error formatting message: {e}")
    return output

def _media_label(message: Message) -> str:
    """What the attachment is, so the agent can decide whether to open or transcribe it."""
    kind = "voice note" if message.is_voice_note else message.media_type
    if message.media_seconds:
        kind += f" {message.media_seconds // 60}:{message.media_seconds % 60:02d}"
    if message.media_type == "document" and message.filename:
        kind += f' "{_one_line(message.filename)}"'
    return kind


MEDIA_HINT = ("(Attachments: download_media(message_id, chat_jid) saves one as a local file to look at; "
              "transcribe_media(message_id, chat_jid) writes down what a voice note, audio or video says.)\n")


def _marks(message: Message) -> str:
    """Receipts on your messages; tags and replies on theirs."""
    marks = []
    if message.is_from_me:
        for word, when in (("played", message.played_at), ("read", message.read_at), ("delivered", message.delivered_at)):
            if when:
                marks.append(f"{word} {when:%Y-%m-%d %H:%M}")
                break
    else:
        if message.mentions_me:
            marks.append("tagged you")
        if message.non_jid_mentions:
            marks.append("tag without names, likely everyone")
        if message.quotes_me:
            marks.append("replied to you")
    if message.forwarded_score >= 5:
        marks.append("forwarded many times")
    elif message.forwarded_score:
        marks.append("forwarded")
    if message.view_once:
        marks.append("view once")
    if message.starred:
        marks.append("starred")
    if message.reactions:
        marks.append(f"reactions: {message.reactions}")
    if message.votes:
        marks.append(f"votes: {message.votes}")
    return f" [{'; '.join(marks)}]" if marks else ""


def _attach_extras(messages: List[Message]) -> None:
    """Reactions and poll votes for these messages, as short summaries."""
    if not messages:
        return
    conn = sqlite3.connect(MESSAGES_DB_PATH)
    try:
        cursor = conn.cursor()
        cursor.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'reactions'")
        if not cursor.fetchone():
            return
        keys = [(m.id, m.chat_jid) for m in messages]
        where = " OR ".join(["(message_id = ? AND chat_jid = ?)"] * len(keys))
        flat = [v for k in keys for v in k]
        by_msg: dict = {}
        cursor.execute(f"SELECT message_id, chat_jid, emoji, count(*) FROM reactions WHERE {where} "
                       "GROUP BY 1, 2, 3 ORDER BY 4 DESC", flat)
        for mid, chat, emoji, n in cursor.fetchall():
            by_msg.setdefault((mid, chat), []).append(f"{emoji} {n}")
        votes: dict = {}
        cursor.execute(f"SELECT poll_id, chat_jid, options FROM poll_votes WHERE "
                       f"{where.replace('message_id', 'poll_id')}", flat)
        for pid, chat, options in cursor.fetchall():
            tally = votes.setdefault((pid, chat), {})
            for name in json.loads(options):
                tally[name] = tally.get(name, 0) + 1
        for m in messages:
            if (m.id, m.chat_jid) in by_msg:
                m.reactions = ", ".join(by_msg[(m.id, m.chat_jid)])
            if (m.id, m.chat_jid) in votes:
                m.votes = ", ".join(f"{k} {v}" for k, v in sorted(votes[(m.id, m.chat_jid)].items(), key=lambda kv: -kv[1]))
    finally:
        conn.close()


def format_messages_list(messages: List[Message], show_chat_info: bool = True) -> None:
    output = ""
    if not messages:
        output += "No messages to display."
        return output

    for i in range(0, len(messages), 400):  # SQLite allows 999 bound values
        _attach_extras(messages[i:i + 400])
    for message in messages:
        output += format_message(message, show_chat_info)
    if any(m.media_type and not m.is_deleted for m in messages):
        output += MEDIA_HINT
    return output

def list_messages(
    after: Optional[str] = None,
    before: Optional[str] = None,
    sender_phone_number: Optional[str] = None,
    chat_jid: Optional[str] = None,
    query: Optional[str] = None,
    limit: int = 20,
    page: int = 0,
    include_context: bool = False,
    context_before: int = 1,
    context_after: int = 1,
    starred: bool = False,
) -> List[Message]:
    """Get messages matching the specified criteria with optional context."""
    limit, page = _clamp(limit, page)
    context_before = max(0, min(int(context_before), 20))
    context_after = max(0, min(int(context_after), 20))
    try:
        conn = sqlite3.connect(MESSAGES_DB_PATH)
        cursor = conn.cursor()

        # Build base query
        query_parts = [f"SELECT {_message_columns(cursor)} FROM messages m JOIN chats c ON m.chat_jid = c.jid"]
        where_clauses = []
        params = []

        # Times are stored as UTC text, so compare with UTC text
        if after:
            where_clauses.append("m.timestamp > ?")
            params.append(_db_time(after, 'after'))

        if before:
            where_clauses.append("m.timestamp < ?")
            params.append(_db_time(before, 'before'))

        if sender_phone_number:
            where_clauses.append("m.sender IN (?, ?)")
            params.extend(_sender_ids(sender_phone_number))

        if chat_jid:
            where_clauses.append("m.chat_jid = ?")
            params.append(chat_jid)

        if query:
            where_clauses.append("LOWER(m.content) LIKE LOWER(?) ESCAPE '\\'")
            params.append(f"%{_like(query)}%")

        if starred:
            where_clauses.append("m.starred = 1")

        if where_clauses:
            query_parts.append("WHERE " + " AND ".join(where_clauses))

        # Add pagination
        offset = page * limit
        query_parts.append("ORDER BY m.timestamp DESC, m.rowid DESC")
        query_parts.append("LIMIT ? OFFSET ?")
        params.extend([limit, offset])

        cursor.execute(" ".join(query_parts), tuple(params))
        result = [_message(row) for row in cursor.fetchall()]

        if include_context and result:
            # Add context for each message, showing each message once even
            # when two matches are close together
            messages_with_context = []
            seen = set()
            for msg in result:
                context = get_message_context(msg.id, context_before, context_after, msg.chat_jid)
                for m in context.before + [context.message] + context.after:
                    if (m.chat_jid, m.id) not in seen:
                        seen.add((m.chat_jid, m.id))
                        messages_with_context.append(m)

            return format_messages_list(messages_with_context, show_chat_info=True)

        # Format and display messages without context
        return format_messages_list(result, show_chat_info=True)

    except sqlite3.Error as e:
        _log(f"Database error: {e}")
        return []
    finally:
        if 'conn' in locals():
            conn.close()


def get_message_context(
    message_id: str,
    before: int = 5,
    after: int = 5,
    chat_jid: Optional[str] = None
) -> MessageContext:
    """Get context around a specific message."""
    before = max(0, min(int(before), 50))
    after = max(0, min(int(after), 50))
    try:
        conn = sqlite3.connect(MESSAGES_DB_PATH)
        cursor = conn.cursor()
        columns = _message_columns(cursor)

        # Get the target message first
        cursor.execute(f"""
            SELECT {columns}
            FROM messages m
            JOIN chats c ON m.chat_jid = c.jid
            WHERE m.id = ? AND (? IS NULL OR m.chat_jid = ?)
            LIMIT 2
        """, (message_id, chat_jid, chat_jid))
        rows = cursor.fetchall()

        if not rows:
            raise ValueError(f"Message with ID {message_id} not found")
        if len(rows) > 1:
            # A sender chooses its message IDs, so one ID can exist in two chats
            raise ValueError(f"Message ID {message_id} is in more than one chat; pass chat_jid")
        target = rows[0]
        target_message = _message(target)
        stored_time, rowid = target[0], target[10]

        # Messages before and after; two in the same second are told apart by
        # the order they were saved
        cursor.execute(f"""
            SELECT {columns}
            FROM messages m
            JOIN chats c ON m.chat_jid = c.jid
            WHERE m.chat_jid = ? AND (m.timestamp < ? OR (m.timestamp = ? AND m.rowid < ?))
            ORDER BY m.timestamp DESC, m.rowid DESC
            LIMIT ?
        """, (target_message.chat_jid, stored_time, stored_time, rowid, before))
        before_messages = [_message(row) for row in reversed(cursor.fetchall())]

        cursor.execute(f"""
            SELECT {columns}
            FROM messages m
            JOIN chats c ON m.chat_jid = c.jid
            WHERE m.chat_jid = ? AND (m.timestamp > ? OR (m.timestamp = ? AND m.rowid > ?))
            ORDER BY m.timestamp ASC, m.rowid ASC
            LIMIT ?
        """, (target_message.chat_jid, stored_time, stored_time, rowid, after))
        after_messages = [_message(row) for row in cursor.fetchall()]

        return MessageContext(
            message=target_message,
            before=before_messages,
            after=after_messages
        )

    except sqlite3.Error as e:
        _log(f"Database error: {e}")
        raise
    finally:
        if 'conn' in locals():
            conn.close()


def list_chats(
    query: Optional[str] = None,
    limit: int = 20,
    page: int = 0,
    include_last_message: bool = True,
    sort_by: str = "last_active",
    archived: Optional[bool] = None,
    muted: Optional[bool] = None,
    groups_only: bool = False,
    people_only: bool = False,
    unread: Optional[bool] = None,
    label: Optional[str] = None,
) -> List[Chat]:
    """Get chats matching the specified criteria."""
    try:
        conn = sqlite3.connect(MESSAGES_DB_PATH)
        cursor = conn.cursor()

        query_parts = [f"SELECT {_chat_columns(cursor)} FROM chats c {LAST_MESSAGE_JOIN}"]

        where_clauses = []
        params = []

        if (archived is not None or muted is not None) and not _has_column(cursor, "chats", "muted_until"):
            raise RuntimeError("This bridge does not save muted and archived chats yet: update and restart it")
        if archived is not None:
            where_clauses.append("c.archived = ?")
            params.append(1 if archived else 0)
        if muted is not None:
            where_clauses.append(MUTED_NOW if muted else NOT_MUTED_NOW)
            params.append(_now_db())
        if (unread is not None or label) and not _has_column(cursor, "chats", "read_until"):
            raise RuntimeError("This bridge does not save unread chats and labels yet: update and restart it")
        if unread is not None:
            where_clauses.append(f"{'' if unread else 'NOT '}(c.marked_unread = 1 OR ({UNREAD_COUNT}) > 0)")
        if label:
            where_clauses.append("""EXISTS (SELECT 1 FROM chat_labels cl JOIN labels l ON l.id = cl.label_id
                WHERE cl.chat_jid = c.jid AND l.deleted = 0 AND LOWER(l.name) = LOWER(?))""")
            params.append(label)
        if groups_only:
            where_clauses.append("c.jid LIKE '%@g.us'")
        if people_only:
            where_clauses.append("c.jid NOT LIKE '%@g.us'")

        if query:
            where_clauses.append("(LOWER(c.name) LIKE LOWER(?) ESCAPE '\\' OR c.jid LIKE ? ESCAPE '\\')")
            params.extend([f"%{_like(query)}%", f"%{_like(query)}%"])

        if where_clauses:
            query_parts.append("WHERE " + " AND ".join(where_clauses))

        # Add sorting
        order_by = "c.last_message_time DESC" if sort_by == "last_active" else "c.name"
        query_parts.append(f"ORDER BY {order_by}")

        # Add pagination
        limit, page = _clamp(limit, page)
        offset = page * limit
        query_parts.append("LIMIT ? OFFSET ?")
        params.extend([limit, offset])

        cursor.execute(" ".join(query_parts), tuple(params))
        return [_chat(row) for row in cursor.fetchall()]

    except sqlite3.Error as e:
        _log(f"Database error: {e}")
        return []
    finally:
        if 'conn' in locals():
            conn.close()


def search_contacts(query: str) -> List[Contact]:
    """Search contacts by name or phone number."""
    try:
        conn = sqlite3.connect(MESSAGES_DB_PATH)
        cursor = conn.cursor()

        # Split query into characters to support partial matching
        search_pattern = '%' + _like(query) + '%'

        match = "(LOWER(c.name) LIKE LOWER(?) ESCAPE '\\' OR LOWER(c.jid) LIKE LOWER(?) ESCAPE '\\')"
        if _has_contacts(cursor):
            # Chats, plus people known only from groups; real names before ~profile names
            cursor.execute(f"""
                SELECT jid, name, phone FROM (
                SELECT c.jid, c.name, k.phone FROM chats c LEFT JOIN contacts k ON k.jid = c.jid
                WHERE ({match} OR k.phone LIKE ? ESCAPE '\\') AND c.jid NOT LIKE '%@g.us'
                UNION ALL
                SELECT c.jid, CASE c.source WHEN 'push' THEN '~' || c.name ELSE c.name END, c.phone
                FROM contacts c
                WHERE ({match} OR c.phone LIKE ? ESCAPE '\\') AND c.jid NOT IN (SELECT jid FROM chats))
                ORDER BY name LIKE '~%', name, jid
                LIMIT 50
            """, (search_pattern,) * 6)
        else:
            cursor.execute(f"""
                SELECT c.jid, c.name, NULL FROM chats c
                WHERE {match} AND c.jid NOT LIKE '%@g.us'
                ORDER BY c.name, c.jid
                LIMIT 50
            """, (search_pattern, search_pattern))

        contacts = cursor.fetchall()

        result = []
        for contact_data in contacts:
            contact = Contact(
                phone_number=contact_data[2] or contact_data[0].split('@')[0],
                name=contact_data[1],
                jid=contact_data[0]
            )
            result.append(contact)

        return result

    except sqlite3.Error as e:
        _log(f"Database error: {e}")
        return []
    finally:
        if 'conn' in locals():
            conn.close()


def get_contact_chats(jid: str, limit: int = 20, page: int = 0) -> List[Chat]:
    """Get all chats involving the contact, once each, newest first.

    Args:
        jid: The contact's JID to search for
        limit: Maximum number of chats to return (default 20)
        page: Page number for pagination (default 0)
    """
    limit, page = _clamp(limit, page)
    try:
        conn = sqlite3.connect(MESSAGES_DB_PATH)
        cursor = conn.cursor()

        cursor.execute(f"""
            SELECT {_chat_columns(cursor)}
            FROM chats c
            {LAST_MESSAGE_JOIN}
            WHERE c.jid = ? OR c.jid IN (SELECT chat_jid FROM messages WHERE sender IN (?, ?))
            ORDER BY c.last_message_time DESC
            LIMIT ? OFFSET ?
        """, (jid, *_sender_ids(jid), limit, page * limit))

        return [_chat(row) for row in cursor.fetchall()]

    except sqlite3.Error as e:
        _log(f"Database error: {e}")
        return []
    finally:
        if 'conn' in locals():
            conn.close()


def get_last_interaction(jid: str) -> str:
    """Get most recent message involving the contact."""
    try:
        conn = sqlite3.connect(MESSAGES_DB_PATH)
        cursor = conn.cursor()

        cursor.execute(f"""
            SELECT {_message_columns(cursor)}
            FROM messages m
            JOIN chats c ON m.chat_jid = c.jid
            WHERE m.sender IN (?, ?) OR c.jid = ?
            ORDER BY m.timestamp DESC, m.rowid DESC
            LIMIT 1
        """, (*_sender_ids(jid), jid))

        msg_data = cursor.fetchone()

        if not msg_data:
            return None

        return format_message(_message(msg_data))

    except sqlite3.Error as e:
        _log(f"Database error: {e}")
        return None
    finally:
        if 'conn' in locals():
            conn.close()


def get_chat(chat_jid: str, include_last_message: bool = True) -> Optional[Chat]:
    """Get chat metadata by JID."""
    try:
        conn = sqlite3.connect(MESSAGES_DB_PATH)
        cursor = conn.cursor()

        if include_last_message:
            query = f"SELECT {_chat_columns(cursor)} FROM chats c {LAST_MESSAGE_JOIN} WHERE c.jid = ?"
        else:
            query = f"SELECT {_chat_columns(cursor, last_message=False)} FROM chats c WHERE c.jid = ?"

        cursor.execute(query, (chat_jid,))
        chat_data = cursor.fetchone()

        return _chat(chat_data) if chat_data else None

    except sqlite3.Error as e:
        _log(f"Database error: {e}")
        return None
    finally:
        if 'conn' in locals():
            conn.close()


def get_direct_chat_by_contact(sender_phone_number: str) -> Optional[Chat]:
    """Get chat metadata by sender phone number."""
    try:
        conn = sqlite3.connect(MESSAGES_DB_PATH)
        cursor = conn.cursor()

        cursor.execute(f"""
            SELECT {_chat_columns(cursor)}
            FROM chats c
            {LAST_MESSAGE_JOIN}
            WHERE c.jid LIKE ? ESCAPE '\\' AND c.jid NOT LIKE '%@g.us'
            ORDER BY c.last_message_time DESC
            LIMIT 1
        """, (f"{_like(sender_phone_number.lstrip('+').strip())}@%",))

        chat_data = cursor.fetchone()

        return _chat(chat_data) if chat_data else None

    except sqlite3.Error as e:
        _log(f"Database error: {e}")
        return None
    finally:
        if 'conn' in locals():
            conn.close()

def send_message(recipient: str, message: str) -> Tuple[bool, str]:
    try:
        # Validate input
        if not recipient:
            return False, "Recipient must be provided"
        
        url = f"{WHATSAPP_API_BASE_URL}/send"
        payload = {
            "recipient": recipient,
            "message": message,
        }
        
        response = requests.post(url, json=payload, headers=_bridge_headers(), timeout=300)
        
        # Check if the request was successful
        if response.status_code == 200:
            result = response.json()
            return result.get("success", False), result.get("message", "Unknown response")
        else:
            return False, f"Error: HTTP {response.status_code} - {response.text}"
            
    except requests.RequestException as e:
        return False, f"Request error: {str(e)}"
    except json.JSONDecodeError:
        return False, f"Error parsing response: {response.text}"
    except Exception as e:
        return False, f"Unexpected error: {str(e)}"

def send_file(recipient: str, media_path: str) -> Tuple[bool, str]:
    try:
        # Validate input
        if not recipient:
            return False, "Recipient must be provided"
        
        if not media_path:
            return False, "Media path must be provided"

        # The bridge checks the path (only the outbox or WHATSAPP_MEDIA_ROOTS)
        url = f"{WHATSAPP_API_BASE_URL}/send"
        payload = {
            "recipient": recipient,
            "media_path": media_path
        }
        
        response = requests.post(url, json=payload, headers=_bridge_headers(), timeout=300)
        
        # Check if the request was successful
        if response.status_code == 200:
            result = response.json()
            return result.get("success", False), result.get("message", "Unknown response")
        else:
            return False, f"Error: HTTP {response.status_code} - {response.text}"
            
    except requests.RequestException as e:
        return False, f"Request error: {str(e)}"
    except json.JSONDecodeError:
        return False, f"Error parsing response: {response.text}"
    except Exception as e:
        return False, f"Unexpected error: {str(e)}"

def send_audio_message(recipient: str, media_path: str) -> Tuple[bool, str]:
    try:
        # Validate input
        if not recipient:
            return False, "Recipient must be provided"
        
        if not media_path:
            return False, "Media path must be provided"

        # The bridge checks the path first, then converts it to a voice
        # message itself, so conversion cannot reach other folders
        url = f"{WHATSAPP_API_BASE_URL}/send"
        payload = {
            "recipient": recipient,
            "media_path": media_path,
            "voice": True
        }
        
        response = requests.post(url, json=payload, headers=_bridge_headers(), timeout=300)
        
        # Check if the request was successful
        if response.status_code == 200:
            result = response.json()
            return result.get("success", False), result.get("message", "Unknown response")
        else:
            return False, f"Error: HTTP {response.status_code} - {response.text}"
            
    except requests.RequestException as e:
        return False, f"Request error: {str(e)}"
    except json.JSONDecodeError:
        return False, f"Error parsing response: {response.text}"
    except Exception as e:
        return False, f"Unexpected error: {str(e)}"

def download_media(message_id: str, chat_jid: str) -> str:
    """Download media from a message and return the local file path.

    Args:
        message_id: The ID of the message containing the media
        chat_jid: The JID of the chat containing the message

    Returns:
        The local file path. Raises RuntimeError with the reason if it fails.
    """
    try:
        url = f"{WHATSAPP_API_BASE_URL}/download"
        payload = {
            "message_id": message_id,
            "chat_jid": chat_jid
        }
        
        response = requests.post(url, json=payload, headers=_bridge_headers(), timeout=300)
        
        if response.status_code == 200:
            result = response.json()
            if result.get("success", False):
                return result.get("path")
            raise RuntimeError(result.get("message", "Unknown error"))
        try:
            reason = response.json().get("message")
        except ValueError:
            reason = response.text.strip()
        raise RuntimeError(f"HTTP {response.status_code}: {reason}")
    except requests.RequestException as e:
        raise RuntimeError(f"Could not reach the WhatsApp bridge: {e}")


# Repeats the bridge's partial index condition (attentionWhere) word for word
ATTENTION_WHERE = "mentions_me = 1 OR non_jid_mentions > 0 OR quotes_me = 1"


def list_mentions(after: Optional[str] = None, include_replies: bool = True, limit: int = 20, page: int = 0) -> str:
    """Messages that tag you (by name or with a tag for everyone) or reply to you, newest first."""
    limit, page = _clamp(limit, page)
    conn = sqlite3.connect(MESSAGES_DB_PATH)
    try:
        cursor = conn.cursor()
        if not _has_column(cursor, "messages", "mentions_me"):
            return "This bridge does not save tags and replies yet: update and restart it."
        cursor.execute("SELECT value FROM meta WHERE key = 'attention_since'")
        since = cursor.fetchone()
        where = f"({ATTENTION_WHERE})" if include_replies else "(m.mentions_me = 1 OR m.non_jid_mentions > 0)"
        params: list = []
        if after:
            where += " AND m.timestamp > ?"
            params.append(_db_time(after, 'after'))
        cursor.execute(f"""
            SELECT {_message_columns(cursor)} FROM messages m JOIN chats c ON m.chat_jid = c.jid
            WHERE m.is_from_me = 0 AND {where}
            ORDER BY m.timestamp DESC, m.rowid DESC LIMIT ? OFFSET ?
        """, (*params, limit, page * limit))
        messages = [_message(row) for row in cursor.fetchall()]
    finally:
        conn.close()
    note = ""
    if since:
        note = f"(Tags and replies are known for messages saved since {_local_time(since[0]):%Y-%m-%d %H:%M}.)\n"
    return note + format_messages_list(messages, show_chat_info=True)


def _person_chats(cursor, chat_jid: str) -> List[str]:
    """A chat, plus the person's other chat: their phone number and private ID can be two chats."""
    jids = {chat_jid}
    if not chat_jid.endswith("@g.us") and _has_contacts(cursor):
        cursor.execute("""
            SELECT b.jid FROM contacts a JOIN contacts b ON b.phone = a.phone
            WHERE a.jid = ? AND a.phone != ''""", (chat_jid,))
        jids.update(row[0] for row in cursor.fetchall())
    return sorted(jids)


def reply_status(chat_jid: str, since: Optional[str] = None) -> Tuple[List[Message], Optional[Message]]:
    """Messages they sent after your last message in the chat (or after `since`,
    a UTC database time, if you have not written), and your last message."""
    conn = sqlite3.connect(MESSAGES_DB_PATH)
    try:
        cursor = conn.cursor()
        chats = _person_chats(cursor, chat_jid)
        marks = ",".join("?" * len(chats))
        columns = _message_columns(cursor)
        cursor.execute(f"""
            SELECT {columns} FROM messages m JOIN chats c ON m.chat_jid = c.jid
            WHERE m.chat_jid IN ({marks}) AND m.is_from_me = 1
            ORDER BY m.timestamp DESC, m.rowid DESC LIMIT 1""", chats)
        row = cursor.fetchone()
        mine = _message(row) if row else None
        start = row[0] if row else since
        if start is None:
            return [], None
        cursor.execute(f"""
            SELECT {columns} FROM messages m JOIN chats c ON m.chat_jid = c.jid
            WHERE m.chat_jid IN ({marks}) AND m.is_from_me = 0 AND m.timestamp > ?
            ORDER BY m.timestamp, m.rowid LIMIT 20""", (*chats, start))
        return [_message(r) for r in cursor.fetchall()], mine
    finally:
        conn.close()


def describe_wait(chat_jid: str, replies: List[Message], mine: Optional[Message], waited: float) -> str:
    if replies:
        return "They answered:\n" + format_messages_list(replies, show_chat_info=True)
    out = f"No answer yet in {chat_jid} after waiting {int(waited)} seconds. Call wait_for_reply again to keep waiting.\n"
    if mine:
        out += "Your last message: " + format_message(mine, show_chat_info=False)
        if not (mine.read_at or mine.delivered_at):
            out += "No delivery or read receipt yet (they may have read receipts turned off).\n"
    return out


def person_chats(chat_jid: str) -> List[str]:
    conn = sqlite3.connect(MESSAGES_DB_PATH)
    try:
        return _person_chats(conn.cursor(), chat_jid)
    finally:
        conn.close()


def watch_presence(jids: List[str], seconds: Optional[int] = None) -> Tuple[Optional[dict], Optional[str]]:
    """Start or extend a typing watch (seconds given) or read its status. Returns (status, refusal)."""
    url = f"{WHATSAPP_API_BASE_URL}/watch"
    try:
        if seconds is None:
            r = requests.get(url, params=[("jid", j) for j in jids], headers=_bridge_headers(), timeout=10)
        else:
            r = requests.post(url, json={"jids": jids, "seconds": seconds}, headers=_bridge_headers(), timeout=30)
    except requests.RequestException as e:
        return None, f"Could not reach the WhatsApp bridge: {e}"
    if r.status_code != 200:
        return None, r.text.strip()
    return r.json(), None


def describe_presence(last_typing: Optional[dict], online: Optional[dict]) -> str:
    out = ""
    if last_typing:
        out += f"They were {last_typing['state']} at {_local_time(last_typing['at']):%H:%M:%S}.\n"
    if online:
        if online.get("online"):
            out += "They are online.\n"
        elif online.get("last_seen") and not online["last_seen"].startswith("0001"):
            out += f"Last seen {_local_time(online['last_seen']):%Y-%m-%d %H:%M}.\n"
    return out


TRANSCRIBABLE = ("audio", "video")


def media_type_of(message_id: str, chat_jid: str) -> Optional[str]:
    conn = sqlite3.connect(MESSAGES_DB_PATH)
    try:
        row = conn.execute("SELECT media_type FROM messages WHERE id = ? AND chat_jid = ?",
                           (message_id, chat_jid)).fetchone()
        return row[0] if row else None
    finally:
        conn.close()


def list_calls(after: Optional[str] = None, limit: int = 20, page: int = 0) -> str:
    """Calls as WhatsApp reported them, newest first."""
    limit, page = _clamp(limit, page)
    conn = sqlite3.connect(MESSAGES_DB_PATH)
    try:
        cursor = conn.cursor()
        cursor.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'calls'")
        if not cursor.fetchone():
            return "This bridge does not save calls yet: update and restart it."
        where, params = "", []
        if after:
            where, params = "WHERE offered_at > ?", [_db_time(after, 'after')]
        cursor.execute(f"""SELECT call_id, caller, group_jid, is_video, is_group, offered_at, accepted_at,
            rejected_at, ended_at, end_reason FROM calls {where}
            ORDER BY offered_at DESC LIMIT ? OFFSET ?""", (*params, limit, page * limit))
        rows = cursor.fetchall()
    finally:
        conn.close()
    if not rows:
        return "No calls saved (calls are saved from when the bridge started keeping them)."
    out = ""
    for call_id, caller, group_jid, video, group, offered, accepted, rejected, ended, reason in rows:
        kind = ("group " if group else "") + ("video call" if video else "voice call")
        line = f"[{_local_time(offered):%Y-%m-%d %H:%M}] {kind} from {_one_line(get_sender_name(caller))}"
        if group_jid:
            line += f" in {group_jid}"
        if accepted:
            line += f"; answered {_local_time(accepted):%H:%M}"
        if rejected:
            line += f"; declined {_local_time(rejected):%H:%M}"
        if ended:
            line += f"; ended {_local_time(ended):%H:%M}" + (f" ({reason})" if reason else "")
        if not (accepted or rejected):
            line += "; no answer seen by this computer"
        out += line + f" [Call ID: {call_id}]\n"
    return out


def _bridge_get(path: str, params: Optional[dict] = None):
    try:
        r = requests.get(f"{WHATSAPP_API_BASE_URL}/{path}", params=params, headers=_bridge_headers(), timeout=30)
    except requests.RequestException as e:
        raise RuntimeError(f"Could not reach the WhatsApp bridge: {e}")
    if r.status_code != 200:
        raise RuntimeError(r.text.strip() or f"HTTP {r.status_code}")
    return r.json()


def get_group_info(group_jid: str) -> dict:
    """Members (with names), admins, description and settings, plus recent changes."""
    info = _bridge_get("group", {"jid": group_jid})
    for m in info.get("members") or []:
        m["name"] = get_sender_name(m.get("phone") or m["jid"].split('@')[0])
    conn = sqlite3.connect(MESSAGES_DB_PATH)
    try:
        cursor = conn.cursor()
        cursor.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'group_changes'")
        changes = []
        if cursor.fetchone():
            cursor.execute("SELECT at, by, kind, detail FROM group_changes WHERE group_jid = ? ORDER BY at DESC LIMIT 20",
                           (group_jid,))
            for at, by, kind, detail in cursor.fetchall():
                if kind in ("joined", "left", "made admin", "no longer admin"):
                    detail = ", ".join(get_sender_name(u) for u in detail.split(",") if u)
                changes.append({"when": f"{_local_time(at):%Y-%m-%d %H:%M}", "by": get_sender_name(by) if by else None,
                                "change": kind, "detail": detail})
    finally:
        conn.close()
    info["recent_changes"] = changes
    return info


def get_contact_info(jid: str) -> dict:
    info = _bridge_get("person", {"jid": jid if '@' in jid else jid.lstrip('+') + "@s.whatsapp.net"})
    info["name"] = get_sender_name(jid)
    return info


def list_blocked() -> List[dict]:
    return [{"number": u, "name": get_sender_name(u)} for u in _bridge_get("blocklist")]


def send_poll(recipient: str, question: str, options: List[str], allow_multiple: bool = False,
              image_paths: Optional[List[str]] = None) -> dict:
    """Ask the bridge to send a poll, with its pictures first if there are any."""
    payload = {"recipient": recipient, "question": question, "options": options, "multiple": allow_multiple}
    if image_paths:
        payload["images"] = image_paths
    try:
        r = requests.post(f"{WHATSAPP_API_BASE_URL}/poll", json=payload, headers=_bridge_headers(), timeout=600)
    except requests.RequestException as e:
        return {"success": False, "message": f"Could not reach the WhatsApp bridge: {e}"}
    if r.status_code == 404:
        return {"success": False, "message": "This bridge cannot send polls yet: update and restart it."}
    try:
        return r.json()
    except ValueError:
        return {"success": False, "message": r.text.strip() or f"HTTP {r.status_code}"}


def get_poll_results(message_id: str, chat_jid: str) -> str:
    """A poll's options in order, with how many picked each and who."""
    conn = sqlite3.connect(MESSAGES_DB_PATH)
    try:
        cursor = conn.cursor()
        cursor.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'poll_options'")
        if not cursor.fetchone():
            return "This bridge does not save polls yet: update and restart it."
        cursor.execute("SELECT name FROM poll_options WHERE poll_id = ? AND chat_jid = ? ORDER BY idx",
                       (message_id, chat_jid))
        options = [row[0] for row in cursor.fetchall()]
        cursor.execute("SELECT voter, options FROM poll_votes WHERE poll_id = ? AND chat_jid = ? ORDER BY at",
                       (message_id, chat_jid))
        votes = cursor.fetchall()
        cursor.execute("SELECT content FROM messages WHERE id = ? AND chat_jid = ?", (message_id, chat_jid))
        row = cursor.fetchone()
        # Your own vote comes from your phone number or private ID
        mine = set()
        for voter, _ in votes:
            cursor.execute("SELECT 1 FROM messages WHERE is_from_me = 1 AND sender = ? LIMIT 1", (voter,))
            if cursor.fetchone():
                mine.add(voter)
    finally:
        conn.close()
    if not options:
        return (f"No poll {message_id} in {chat_jid} is known: polls are only known from when the "
                "bridge began saving them.")
    voters: dict = {name: [] for name in options}
    for voter, chosen in votes:
        for name in json.loads(chosen):
            voters.setdefault(name, []).append("you" if voter in mine else _one_line(get_sender_name(voter)))
    question = row[0] if row and row[0] else message_id
    # Saved as "[poll] question: option / option"
    question = question.removeprefix("[poll] ").removesuffix(": " + " / ".join(options))
    out = f"Poll: {_one_line(question)}\n"
    out += f"{len(votes)} {'person' if len(votes) == 1 else 'people'} voted.\n"
    for name, who in voters.items():
        out += f"- {name}: {len(who)}" + (f" ({', '.join(who)})" if who else "") + "\n"
    return out
