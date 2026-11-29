//! Local bridge to the browser belonging to this agent's thread.
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
pub const SERVER_ARG: &str = "--browser-mcp";
pub const SERVER: &str = "kiln_browser";
/// Tools that only read the page; adapters may run them without asking.
pub const READ_ONLY_TOOLS: [&str; 3] = ["browser_status", "browser_snapshot", "browser_wait_for"];
/// The same tools under Claude Code's `mcp__<server>__<tool>` names.
pub const CLAUDE_READ_ONLY_TOOLS: [&str; 3] = [
    "mcp__kiln_browser__browser_status",
    "mcp__kiln_browser__browser_snapshot",
    "mcp__kiln_browser__browser_wait_for",
];

fn tools() -> Value {
    let mut tools = tool_list();
    // Every tool can address one tab; without it, the tab the agent last used, else the one shown.
    for tool in tools.as_array_mut().into_iter().flatten() {
        tool["inputSchema"]["properties"]["tab"] = json!({"type": "integer",
            "description": "Browser tab id from browser_status. Defaults to the tab you last used, else the one the user is viewing."});
    }
    tools
}

fn tool_list() -> Value {
    let string = |description: &str| json!({"type": "string", "description": description});
    let ref_ = string("Element ref from the latest browser_snapshot, such as e12.");
    json!([
        {
            "name": "browser_status",
            "description": "Report a browser tab's URL, title, loading state, viewport, last load error, and whether the user has taken control, plus every browser tab open in this thread.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"title": "Browser status", "readOnlyHint": true, "openWorldHint": false},
        },
        {
            "name": "browser_navigate",
            "description": "Open a URL in a browser tab in this thread's side panel and wait for it to load. Use it to check a local dev server, for example http://localhost:3000. The session is private to this thread. Pass `url`, or `history` to go back, forward, or reload.",
            "inputSchema": {"type": "object", "properties": {
                "url": string("HTTP or HTTPS URL. A bare host or port, such as localhost:5173, uses http."),
                "history": {"type": "string", "enum": ["back", "forward", "reload"]},
                "new_tab": {"type": "boolean", "description": "Open the URL in a new browser tab instead of reusing one."},
            }, "additionalProperties": false},
            "annotations": {"title": "Navigate browser", "readOnlyHint": false, "openWorldHint": true},
        },
        {
            "name": "browser_snapshot",
            "description": "Read the current page as an accessibility tree. Interactive elements carry a [ref=eN] to use with browser_act. Also returns console errors and failed loads since the last snapshot. Refs expire on navigation or the next snapshot. Set `image` to true only when you need to see the layout; it returns a PNG screenshot.",
            "inputSchema": {"type": "object", "properties": {
                "image": {"type": "boolean", "description": "Include a screenshot. Defaults to false."},
            }, "additionalProperties": false},
            "annotations": {"title": "Inspect page", "readOnlyHint": true, "openWorldHint": false},
        },
        {
            "name": "browser_act",
            "description": "Interact with an element from browser_snapshot. click: press a button, link, or checkbox. type: enter `text`; `clear` replaces the existing value. press: send one `key`, such as Enter or Escape, to the element or the focused one. select: choose `values` in a native <select> by value or label. hover: move the pointer over it. scroll: by `delta_x`/`delta_y` pixels, on the element or the page. Waits for any navigation it causes. Events are synthesized in the page, so take a new snapshot to confirm the effect.",
            "inputSchema": {"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["click", "type", "press", "select", "hover", "scroll"]},
                "ref": ref_,
                "text": string("Text for type."),
                "clear": {"type": "boolean", "description": "For type: replace the current value."},
                "key": string("For press: a key name such as Enter, Escape, ArrowDown, or Tab."),
                "values": {"type": "array", "items": {"type": "string"}, "description": "For select."},
                "delta_x": {"type": "number"},
                "delta_y": {"type": "number", "description": "For scroll: positive scrolls down."},
            }, "required": ["kind"], "additionalProperties": false},
            "annotations": {"title": "Act in page", "readOnlyHint": false, "destructiveHint": true, "openWorldHint": true},
        },
        {
            "name": "browser_evaluate",
            "description": "Run JavaScript in the page as the body of an async function and return the JSON value of its `return`, for example `return document.title`. It can change page state and data; act only as the user asked.",
            "inputSchema": {"type": "object", "properties": {
                "script": {"type": "string", "maxLength": 32000},
            }, "required": ["script"], "additionalProperties": false},
            "annotations": {"title": "Evaluate JavaScript", "readOnlyHint": false, "destructiveHint": true, "openWorldHint": true},
        },
        {
            "name": "browser_wait_for",
            "description": "Wait until the page shows all given conditions: `text` in the visible text, a CSS `selector` that matches, or a `url` substring.",
            "inputSchema": {"type": "object", "properties": {
                "text": {"type": "string"},
                "selector": {"type": "string"},
                "url": {"type": "string"},
                "timeout_ms": {"type": "number", "description": "At most 30000. Defaults to 10000."},
            }, "additionalProperties": false},
            "annotations": {"title": "Wait for page", "readOnlyHint": true, "openWorldHint": false},
        },
        {
            "name": "browser_resize",
            "description": "Set the page viewport to test responsive layouts: a `preset` (fill, phone, tablet, desktop) or an exact `width` and `height` in CSS pixels. The panel scales it to fit.",
            "inputSchema": {"type": "object", "properties": {
                "preset": {"type": "string", "enum": ["fill", "phone", "tablet", "desktop"]},
                "width": {"type": "number"},
                "height": {"type": "number"},
            }, "additionalProperties": false},
            "annotations": {"title": "Resize viewport", "readOnlyHint": false, "openWorldHint": false},
        },
    ])
}

/// The native action for a tool, with arguments renamed to the native side's names.
fn request(tool: &str, arguments: &Value) -> Option<Value> {
    let action = tool.strip_prefix("browser_")?;
    if !tool_list().as_array()?.iter().any(|t| t["name"] == tool) {
        return None;
    }
    let mut request = arguments.as_object().cloned().unwrap_or_default();
    for (from, to) in [("delta_x", "deltaX"), ("delta_y", "deltaY")] {
        if let Some(value) = request.remove(from) {
            request.insert(to.into(), value);
        }
    }
    request.insert("action".into(), action.into());
    Some(Value::Object(request))
}

/// MCP content for a native reply.
fn content(reply: &Value) -> Value {
    let mut text = Vec::new();
    if let Some(error) = reply["error"].as_str() {
        text.push(format!("Error: {error}"));
    }
    if let Some(message) = reply["text"].as_str() {
        text.push(message.to_string());
    }
    if let Some(status) = reply.get("status") {
        text.push(format!("Status: {status}"));
    }
    if let Some(tabs) = reply["tabs"].as_array().filter(|tabs| tabs.len() > 1) {
        text.push(format!("Tabs in this thread: {}", Value::Array(tabs.clone())));
    }
    if let Some(console) = reply["console"].as_array() {
        let lines: Vec<_> = console.iter().filter_map(Value::as_str).collect();
        text.push(format!("Console since last snapshot:\n{}", lines.join("\n")));
    }
    if let Some(error) = reply["pageError"].as_str() {
        text.push(format!("Could not read the page: {error}"));
    }
    if let Some(page) = reply["page"].as_str() {
        text.push(format!("Page:\n{page}"));
    }
    if let Some(error) = reply["imageError"].as_str() {
        text.push(format!("Screenshot failed: {error}"));
    }
    let mut blocks = vec![json!({"type": "text", "text": text.join("\n\n")})];
    if let Some(image) = reply["image"].as_str() {
        blocks.push(json!({"type": "image", "data": image, "mimeType": "image/png"}));
    }
    json!({"isError": reply.get("error").is_some(), "content": blocks})
}

pub fn serve(
    path: &std::path::Path,
    input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    for line in input.lines() {
        let Ok(message) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        let Some(id) = message.get("id") else {
            continue;
        };
        let params = &message["params"];
        let result = match message["method"].as_str() {
            Some("initialize") => {
                json!({"protocolVersion":params["protocolVersion"].as_str().unwrap_or("2024-11-05"),"capabilities":{"tools":{}},"serverInfo":{"name":SERVER,"version":env!("CARGO_PKG_VERSION")}})
            }
            Some("ping") => json!({}),
            Some("tools/list") => json!({ "tools": tools() }),
            Some("tools/call") => match params["name"].as_str().and_then(|name| request(name, &params["arguments"])) {
                Some(request) => match call(path, &request) {
                    Ok(reply) => content(&reply),
                    Err(error) => json!({"isError": true, "content": [{"type": "text",
                        "text": format!("The browser is unavailable: {error}")}]}),
                },
                None => json!({"isError": true, "content": [{"type": "text", "text": "Unknown browser tool."}]}),
            },
            _ => {
                writeln!(
                    output,
                    "{}",
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unknown method"}})
                )?;
                output.flush()?;
                continue;
            }
        };
        writeln!(
            output,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"result":result})
        )?;
        output.flush()?;
    }
    Ok(())
}
#[cfg(unix)]
fn call(path: &std::path::Path, request: &Value) -> io::Result<Value> {
    use std::{io::Read, os::unix::net::UnixStream, time::Duration};
    let body = serde_json::to_string(request)?;
    if body.len() > 65536 {
        return Err(io::Error::other("Browser request too large"));
    }
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    writeln!(stream, "{body}")?;
    let mut reply = String::new();
    // Screenshots arrive inline as base64.
    BufReader::new(stream.take(32 << 20)).read_line(&mut reply)?;
    serde_json::from_str(&reply).map_err(io::Error::other)
}
#[cfg(unix)]
use std::io::BufReader;
#[cfg(not(unix))]
fn call(_: &std::path::Path, _: &Value) -> io::Result<Value> {
    Err(io::Error::other("Browser unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn serves_protocol_and_reports_disconnected_browser() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"browser_snapshot\",\"arguments\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"browser_launch_rockets\",\"arguments\":{}}}\n"
        );
        let mut output = Vec::new();
        serve(
            std::path::Path::new("/nonexistent/kiln-browser.sock"),
            input.as_bytes(),
            &mut output,
        )
        .unwrap();
        let replies: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[0]["result"]["serverInfo"]["name"], SERVER);
        let names: Vec<_> = replies[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].clone()).collect();
        assert!(names.contains(&json!("browser_act")) && names.contains(&json!("browser_snapshot")));
        for (name, claude) in READ_ONLY_TOOLS.iter().zip(CLAUDE_READ_ONLY_TOOLS) {
            assert!(names.contains(&json!(name)));
            assert_eq!(claude, format!("mcp__{SERVER}__{name}"));
        }
        assert_eq!(replies[2]["result"]["isError"], true);
        assert_eq!(replies[3]["result"]["content"][0]["text"], "Unknown browser tool.");
    }

    #[test]
    fn maps_tools_to_native_requests() {
        let request = request("browser_act", &json!({"kind": "scroll", "delta_y": 400})).unwrap();
        assert_eq!(request, json!({"action": "act", "kind": "scroll", "deltaY": 400}));
        assert!(super::request("browser_nope", &json!({})).is_none());
        for tool in tools().as_array().unwrap() {
            assert_eq!(tool["inputSchema"]["properties"]["tab"]["type"], "integer");
        }
    }

    #[test]
    fn renders_snapshot_replies_with_screenshot() {
        let reply = json!({"status": {"url": "http://localhost:3000/"}, "page": "- button \"Save\" [ref=e1]",
            "console": ["[error] boom"], "image": "iVBOR"});
        let result = content(&reply);
        assert_eq!(result["isError"], false);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("[ref=e1]") && text.contains("[error] boom"));
        assert_eq!(result["content"][1], json!({"type": "image", "data": "iVBOR", "mimeType": "image/png"}));
        assert_eq!(content(&json!({"error": "taken control"}))["isError"], true);
    }
}
