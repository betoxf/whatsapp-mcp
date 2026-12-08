from typing import List, Dict, Any, Optional
from mcp.server.fastmcp import FastMCP
from bridge import install as install_bridge, needs_bridge
from whatsapp import (
    search_contacts as whatsapp_search_contacts,
    list_messages as whatsapp_list_messages,
    list_chats as whatsapp_list_chats,
    get_chat as whatsapp_get_chat,
    get_direct_chat_by_contact as whatsapp_get_direct_chat_by_contact,
    get_contact_chats as whatsapp_get_contact_chats,
    get_last_interaction as whatsapp_get_last_interaction,
    get_message_context as whatsapp_get_message_context,
    send_message as whatsapp_send_message,
    send_file as whatsapp_send_file,
    send_audio_message as whatsapp_audio_voice_message,
    download_media as whatsapp_download_media,
    list_mentions as whatsapp_list_mentions,
    reply_status as whatsapp_reply_status,
    describe_wait as whatsapp_describe_wait,
    person_chats as whatsapp_person_chats,
    watch_presence as whatsapp_watch_presence,
    describe_presence as whatsapp_describe_presence,
    media_type_of as whatsapp_media_type_of,
    TRANSCRIBABLE,
    _now_db,
    list_calls as whatsapp_list_calls,
    get_group_info as whatsapp_get_group_info,
    get_contact_info as whatsapp_get_contact_info,
    list_blocked as whatsapp_list_blocked,
    send_poll as whatsapp_send_poll,
    get_poll_results as whatsapp_get_poll_results,
)
import asyncio
import os
import shlex
import time
from bridge import ensure_bridge

# Initialize FastMCP server
mcp = FastMCP("whatsapp")

@mcp.tool()
@needs_bridge
def search_contacts(query: str) -> List[Dict[str, Any]]:
    """Search WhatsApp contacts by name or phone number.
    
    Args:
        query: Search term to match against contact names or phone numbers
    """
    contacts = whatsapp_search_contacts(query)
    return contacts

@mcp.tool()
@needs_bridge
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
) -> List[Dict[str, Any]]:
    """Get WhatsApp messages matching specified criteria with optional context.
    
    Args:
        after: Optional ISO-8601 time to only return messages after it (no time zone means this computer's local time)
        before: Optional ISO-8601 time to only return messages before it (no time zone means this computer's local time)
        sender_phone_number: Optional phone number to filter messages by sender
        chat_jid: Optional chat JID to filter messages by chat
        query: Optional search term to filter messages by content
        limit: Maximum number of messages to return (default 20)
        page: Page number for pagination (default 0)
        include_context: Whether to include messages before and after matches (default False)
        context_before: Number of messages to include before each match (default 1)
        context_after: Number of messages to include after each match (default 1)
        starred: Only messages you starred
    """
    messages = whatsapp_list_messages(
        after=after,
        before=before,
        sender_phone_number=sender_phone_number,
        chat_jid=chat_jid,
        query=query,
        limit=limit,
        page=page,
        include_context=include_context,
        context_before=context_before,
        context_after=context_after,
        starred=starred,
    )
    return messages

@mcp.tool()
@needs_bridge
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
) -> List[Dict[str, Any]]:
    """Get WhatsApp chats matching specified criteria. Each chat says whether it is
    muted (and until when), archived or pinned, how many messages you have not read
    (counted from when the bridge began tracking it), its disappearing-messages timer and
    labels; null means not known yet.
    
    Args:
        query: Optional search term to filter chats by name or JID
        limit: Maximum number of chats to return (default 20)
        page: Page number for pagination (default 0)
        include_last_message: Whether to include the last message in each chat (default True)
        sort_by: Field to sort results by, either "last_active" or "name" (default "last_active")
        archived: Optional: true for only archived chats, false for only chats not archived
        muted: Optional: true for only muted (silenced) chats, false for only chats not muted
        groups_only: Only groups
        people_only: Only chats with one person
        unread: Optional: true for chats with messages you have not read (or marked unread), false for read ones
        label: Optional: only chats with this WhatsApp Business label
    """
    chats = whatsapp_list_chats(
        query=query,
        limit=limit,
        page=page,
        include_last_message=include_last_message,
        sort_by=sort_by,
        archived=archived,
        muted=muted,
        groups_only=groups_only,
        people_only=people_only,
        unread=unread,
        label=label,
    )
    return chats

@mcp.tool()
@needs_bridge
def get_chat(chat_jid: str, include_last_message: bool = True) -> Dict[str, Any]:
    """Get WhatsApp chat metadata by JID.
    
    Args:
        chat_jid: The JID of the chat to retrieve
        include_last_message: Whether to include the last message (default True)
    """
    chat = whatsapp_get_chat(chat_jid, include_last_message)
    return chat

@mcp.tool()
@needs_bridge
def get_direct_chat_by_contact(sender_phone_number: str) -> Dict[str, Any]:
    """Get WhatsApp chat metadata by sender phone number.
    
    Args:
        sender_phone_number: The phone number to search for
    """
    chat = whatsapp_get_direct_chat_by_contact(sender_phone_number)
    return chat

@mcp.tool()
@needs_bridge
def get_contact_chats(jid: str, limit: int = 20, page: int = 0) -> List[Dict[str, Any]]:
    """Get all WhatsApp chats involving the contact.
    
    Args:
        jid: The contact's JID to search for
        limit: Maximum number of chats to return (default 20)
        page: Page number for pagination (default 0)
    """
    chats = whatsapp_get_contact_chats(jid, limit, page)
    return chats

@mcp.tool()
@needs_bridge
def get_last_interaction(jid: str) -> str:
    """Get most recent WhatsApp message involving the contact.
    
    Args:
        jid: The JID of the contact to search for
    """
    message = whatsapp_get_last_interaction(jid)
    return message

@mcp.tool()
@needs_bridge
def get_message_context(
    message_id: str,
    before: int = 5,
    after: int = 5,
    chat_jid: Optional[str] = None
) -> Dict[str, Any]:
    """Get context around a specific WhatsApp message.
    
    Args:
        message_id: The ID of the message to get context for
        before: Number of messages to include before the target message (default 5)
        after: Number of messages to include after the target message (default 5)
        chat_jid: The chat the message is in. Needed when the same message ID is in more than one chat.
    """
    context = whatsapp_get_message_context(message_id, before, after, chat_jid)
    return context

@mcp.tool()
@needs_bridge
def send_message(
    recipient: str,
    message: str
) -> Dict[str, Any]:
    """Send a WhatsApp message to a person or group. For group chats use the JID.

    Args:
        recipient: The recipient - either a phone number with country code but no + or other symbols,
                 or a JID (e.g., "123456789@s.whatsapp.net" or a group JID like "123456789@g.us")
        message: The message text to send
    
    Returns:
        A dictionary containing success status and a status message
    """
    # Validate input
    if not recipient:
        return {
            "success": False,
            "message": "Recipient must be provided"
        }
    
    # Call the whatsapp_send_message function with the unified recipient parameter
    success, status_message = whatsapp_send_message(recipient, message)
    return {
        "success": success,
        "message": status_message
    }

@mcp.tool()
@needs_bridge
def send_file(recipient: str, media_path: str) -> Dict[str, Any]:
    """Send a file such as a picture, raw audio, video or document via WhatsApp to the specified recipient. For group messages use the JID.
    
    Args:
        recipient: The recipient - either a phone number with country code but no + or other symbols,
                 or a JID (e.g., "123456789@s.whatsapp.net" or a group JID like "123456789@g.us")
        media_path: The absolute path to the media file to send (image, video, document).
                    Files are only sent from the bridge's outbox folder (whatsapp-bridge/outbox)
                    or the folders in WHATSAPP_MEDIA_ROOTS; copy the file there first.
    
    Returns:
        A dictionary containing success status and a status message
    """
    
    # Call the whatsapp_send_file function
    success, status_message = whatsapp_send_file(recipient, media_path)
    return {
        "success": success,
        "message": status_message
    }

@mcp.tool()
@needs_bridge
def send_audio_message(recipient: str, media_path: str) -> Dict[str, Any]:
    """Send any audio file as a WhatsApp voice message to the specified recipient. For group messages use the JID. The bridge converts non-.ogg audio with ffmpeg; if ffmpeg is missing, use send_file instead.
    
    Args:
        recipient: The recipient - either a phone number with country code but no + or other symbols,
                 or a JID (e.g., "123456789@s.whatsapp.net" or a group JID like "123456789@g.us")
        media_path: The absolute path to the audio file to send, in the bridge's outbox folder
                    (whatsapp-bridge/outbox) or a WHATSAPP_MEDIA_ROOTS folder
    
    Returns:
        A dictionary containing success status and a status message
    """
    success, status_message = whatsapp_audio_voice_message(recipient, media_path)
    return {
        "success": success,
        "message": status_message
    }

@mcp.tool()
@needs_bridge
def download_media(message_id: str, chat_jid: str) -> Dict[str, Any]:
    """Download the photo, video, voice note, audio, sticker or document of a message and get
    the local file path, to look at it or pass it to other tools. Messages show their
    attachment with its message ID and chat JID.
    
    Args:
        message_id: The ID of the message containing the media
        chat_jid: The JID of the chat containing the message
    
    Returns:
        A dictionary containing success status, a status message, and the file path if successful
    """
    try:
        file_path = whatsapp_download_media(message_id, chat_jid)
    except RuntimeError as e:
        return {
            "success": False,
            "message": f"Failed to download media: {e}"
        }
    return {
        "success": True,
        "message": "Media downloaded successfully",
        "file_path": file_path
    }

@mcp.tool()
@needs_bridge
def list_mentions(after: Optional[str] = None, include_replies: bool = True, limit: int = 20, page: int = 0) -> str:
    """Messages that tag you in a group (by name, or a tag without names, which is likely a tag
    for everyone) or reply to one of your messages, newest first. Only messages saved since the
    bridge started tracking this are known; the answer says since when.

    Args:
        after: Optional ISO-8601 time to only return messages after it (no time zone means this computer's local time)
        include_replies: Also include replies to your messages (default True)
        limit: Maximum number of messages to return (default 20)
        page: Page number for pagination (default 0)
    """
    return whatsapp_list_mentions(after=after, include_replies=include_replies, limit=limit, page=page)


MAX_WAIT_SECONDS = 600


@mcp.tool()
async def wait_for_reply(chat_jid: str, timeout_seconds: int = 120, watch_typing: bool = False) -> str:
    """Wait until someone answers in a chat: returns the messages they sent after your last
    message there, as soon as there are any (at once if they already answered). If nobody
    answers in time, says so, with whether your last message was delivered or read; call it
    again to keep waiting. This waits within this conversation; it does not run in the background.

    Args:
        chat_jid: The chat to watch (a person's chat or a group)
        timeout_seconds: How long to wait, at most 600 (default 120)
        watch_typing: Also report whether they are typing or online. This marks you online
            for your contacts while waiting, so the bridge only allows it with
            WHATSAPP_ALLOW_ONLINE=1 (default False)
    """
    ensure_bridge()
    timeout = max(0, min(int(timeout_seconds), MAX_WAIT_SECONDS))
    started, since = time.monotonic(), _now_db()
    jids = whatsapp_person_chats(chat_jid) if watch_typing else []
    note, last_typing, online = "", None, None
    if watch_typing:
        _, refusal = whatsapp_watch_presence(jids, timeout + 10)
        if refusal:
            note, jids = f"Typing not watched: {refusal}\n", []
    while True:
        replies, mine = whatsapp_reply_status(chat_jid, since)
        waited = time.monotonic() - started
        if jids:
            status, _ = whatsapp_watch_presence(jids)
            if status:
                last_typing = status.get("typing") or last_typing
                online = status.get("online") or online
        if replies or waited >= timeout:
            out = whatsapp_describe_wait(chat_jid, replies, mine, waited)
            if not replies:
                out += whatsapp_describe_presence(last_typing, online)
            return note + out
        await asyncio.sleep(2)

TRANSCRIBE_TIMEOUT = 900  # seconds


@mcp.tool()
async def transcribe_media(message_id: str, chat_jid: str) -> str:
    """Write down what a voice note, audio or video says. Downloads it, then runs the
    transcription command set in WHATSAPP_TRANSCRIBE_COMMAND (the file path is added at the end).
    The command decides where the audio goes; without one, use download_media and your own tools.

    Args:
        message_id: The ID of the message with the voice note, audio or video
        chat_jid: The JID of the chat containing the message
    """
    ensure_bridge()
    command = os.environ.get("WHATSAPP_TRANSCRIBE_COMMAND", "").strip()
    if not command:
        return ("No transcription command is set (WHATSAPP_TRANSCRIBE_COMMAND). "
                "Use download_media to get the file and transcribe it with your own tools.")
    kind = whatsapp_media_type_of(message_id, chat_jid)
    if kind not in TRANSCRIBABLE:
        return f"Message {message_id} has no voice note, audio or video (it has: {kind or 'nothing'})."
    try:
        path = await asyncio.to_thread(whatsapp_download_media, message_id, chat_jid)
    except RuntimeError as e:
        return f"Could not download it: {e}"
    proc = await asyncio.create_subprocess_exec(
        *shlex.split(command), path, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
    try:
        out, err = await asyncio.wait_for(proc.communicate(), TRANSCRIBE_TIMEOUT)
    except asyncio.TimeoutError:
        proc.kill()
        return f"Transcription took longer than {TRANSCRIBE_TIMEOUT} seconds and was stopped. The file is at {path}."
    if proc.returncode != 0:
        return f"Transcription failed ({proc.returncode}): {err.decode(errors='replace').strip()[-500:]}. The file is at {path}."
    text = out.decode(errors="replace").strip()
    return f"Transcript of {kind} {message_id} (file: {path}):\n{text or '(no speech found)'}"

@mcp.tool()
@needs_bridge
def list_calls(after: Optional[str] = None, limit: int = 20, page: int = 0) -> str:
    """Voice and video calls as WhatsApp reported them, newest first: who called, when, and
    whether it was answered, declined or ended (with WhatsApp's reason). Only calls since the
    bridge began saving them are known.

    Args:
        after: Optional ISO-8601 time to only return calls after it (no time zone means this computer's local time)
        limit: Maximum number of calls to return (default 20)
        page: Page number for pagination (default 0)
    """
    return whatsapp_list_calls(after=after, limit=limit, page=page)


@mcp.tool()
@needs_bridge
def get_group_info(group_jid: str) -> Dict[str, Any]:
    """A group's members (with names and who is admin), description, settings and recent
    changes (who joined, left, was made admin, renamed it). Asks WhatsApp, at most every 10 minutes per group.

    Args:
        group_jid: The group's JID (ends in @g.us)
    """
    try:
        return whatsapp_get_group_info(group_jid)
    except RuntimeError as e:
        return {"error": str(e)}


@mcp.tool()
@needs_bridge
def get_contact_info(jid: str) -> Dict[str, Any]:
    """A person's WhatsApp "about" text, profile picture link, business name and whether you
    blocked them. Asks WhatsApp, at most every 10 minutes per person.

    Args:
        jid: The person's JID or phone number
    """
    try:
        return whatsapp_get_contact_info(jid)
    except RuntimeError as e:
        return {"error": str(e)}


@mcp.tool()
@needs_bridge
def list_blocked_contacts() -> List[Dict[str, Any]]:
    """The people you have blocked on WhatsApp."""
    try:
        return whatsapp_list_blocked()
    except RuntimeError as e:
        return [{"error": str(e)}]

@mcp.tool()
@needs_bridge
def send_poll(
    recipient: str,
    question: str,
    options: List[str],
    allow_multiple: bool = False,
    image_paths: Optional[List[str]] = None,
) -> Dict[str, Any]:
    """Send a WhatsApp poll people answer with a tap. For group chats use the JID.

    WhatsApp polls cannot hold pictures, so to show pictures give one per option in
    image_paths: each picture is sent first with its option's name as the caption
    ("1. Red truck"), then the poll with the same numbered options.

    Args:
        recipient: A phone number with country code but no + or other symbols, or a JID
                   (a person's "...@s.whatsapp.net" or a group's "...@g.us")
        question: The poll question
        options: 2 to 12 different options
        allow_multiple: Let people pick more than one option (default: just one)
        image_paths: Optional, one picture path per option, in the same order; use "" for an
                     option without a picture. Pictures are only sent from the bridge's outbox
                     folder (whatsapp-bridge/outbox) or the folders in WHATSAPP_MEDIA_ROOTS.

    Returns:
        success, a status message, the poll's message ID (for get_poll_results) and the
        picture message IDs
    """
    return whatsapp_send_poll(recipient, question, options, allow_multiple, image_paths)


@mcp.tool()
@needs_bridge
def get_poll_results(message_id: str, chat_jid: str) -> str:
    """How a poll is going: each option with how many picked it and who. Works for polls you
    sent and polls others sent, as long as the bridge saw the poll (votes arrive live; use
    wait_for_reply to wait for activity in the chat).

    Args:
        message_id: The poll's message ID (from send_poll or list_messages)
        chat_jid: The chat the poll is in
    """
    return whatsapp_get_poll_results(message_id, chat_jid)


if __name__ == "__main__":
    # Start the bridge on demand; it stops when this server exits
    install_bridge()
    mcp.run(transport='stdio')