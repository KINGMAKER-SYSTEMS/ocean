use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

fn main() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        if let Some(response) = respond(&line?) {
            writeln!(stdout, "{response}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn respond(line: &str) -> Option<Value> {
    let request: Value = serde_json::from_str(line).ok()?;
    let id = request.get("id").filter(|id| !id.is_null())?;
    let params = &request["params"];
    let result = match request["method"].as_str() {
        Some("list_tools") => Ok(json!({"tools": [{
            "name": "echo",
            "description": "Return the provided message.",
            "inputSchema": {
                "type": "object",
                "properties": {"message": {"type": "string"}},
                "required": ["message"]
            }
        }]})),
        Some("invoke_tool") if params["name"] == "echo" => params["args"]["message"]
            .as_str()
            .map(|message| json!({"message": message}))
            .ok_or((-32602, "args.message must be a string")),
        _ => Err((-32601, "unknown method or tool")),
    };
    Some(match result {
        Ok(value) => json!({"jsonrpc": "2.0", "id": id, "result": value}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    })
}
