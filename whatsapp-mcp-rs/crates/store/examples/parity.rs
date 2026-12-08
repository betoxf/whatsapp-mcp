//! Runs the calls examples/parity.py made, on the same database, and prints
//! them with the Rust results in the same JSON shape. Reads only.
//!
//!     cargo run -p wa-store --example parity -- messages.db python.json > rust.json

use serde_json::{Value, json};
use wa_store::{Error, Store};

fn arg<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

fn num(args: &Value, name: &str, default: i64) -> i64 {
    args.get(name).and_then(Value::as_i64).unwrap_or(default)
}

fn to<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap()
}

fn run(s: &Store, f: &str, a: &Value) -> wa_store::Result<Value> {
    let req = |n| arg(a, n).unwrap_or_default();
    Ok(match f {
        "list_chats" => to(&s.list_chats(&serde_json::from_value(a.clone()).unwrap())?),
        "list_messages" => json!(s.list_messages(&serde_json::from_value(a.clone()).unwrap())?),
        "list_mentions" => json!(s.list_mentions(
            arg(a, "after"),
            a.get("include_replies").and_then(Value::as_bool).unwrap_or(true),
            num(a, "limit", 20),
            num(a, "page", 0)
        )?),
        "list_calls" => json!(s.list_calls(arg(a, "after"), num(a, "limit", 20), num(a, "page", 0))?),
        "search_contacts" => to(&s.search_contacts(req("query"))?),
        "get_chat" => to(&s.get_chat(
            req("chat_jid"),
            a.get("include_last_message").and_then(Value::as_bool).unwrap_or(true),
        )?),
        "get_contact_chats" => to(&s.get_contact_chats(req("jid"), num(a, "limit", 20), num(a, "page", 0))?),
        "get_last_interaction" => json!(s.get_last_interaction(req("jid"))?),
        "get_direct_chat_by_contact" => to(&s.get_direct_chat_by_contact(req("sender_phone_number"))?),
        "person_chats" => json!(s.person_chats(req("chat_jid"))?),
        "wait" => {
            let (replies, mine) = s.reply_status(req("chat_jid"), arg(a, "since"))?;
            let text = s.describe_wait(req("chat_jid"), &replies, mine.as_ref(), 5.0)?;
            json!({"replies": replies, "mine": mine, "text": text})
        }
        "group_changes" => to(&s.group_changes(req("group_jid"))?),
        "get_message_context" => to(&s.get_message_context(
            req("message_id"),
            num(a, "before", 5),
            num(a, "after", 5),
            arg(a, "chat_jid"),
        )?),
        "media_type_of" => json!(s.media_type_of(req("message_id"), req("chat_jid"))?),
        "get_sender_name" => json!(s.get_sender_name(req("sender_jid"))),
        "get_poll_results" => json!(s.get_poll_results(req("message_id"), req("chat_jid"))?),
        other => panic!("unknown call {other}"),
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, db, calls] = args.as_slice() else {
        eprintln!("usage: parity messages.db python.json");
        std::process::exit(2);
    };
    let store = Store::open_read_only(db).expect("open the database");
    let calls: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(calls).unwrap()).unwrap();
    let mut out = Vec::new();
    for c in calls {
        let (f, a) = (c["fn"].as_str().unwrap(), &c["args"]);
        let result = match run(&store, f, a) {
            Ok(v) => v,
            Err(Error::Invalid(e)) => json!({"error": format!("ValueError: {e}")}),
            Err(Error::Outdated(e)) => json!({"error": format!("RuntimeError: {e}")}),
            Err(e) => json!({"error": format!("DatabaseError: {e}")}),
        };
        out.push(json!({"fn": f, "args": a, "out": result}));
    }
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
