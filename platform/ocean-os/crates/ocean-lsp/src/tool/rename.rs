//! A new name for a symbol or for a file, in every file that uses the old one.

use std::path::Path;

use ocean_runtime::tools::save::{save_all, save_all_and_move, with_notes, Move};
use ocean_runtime::types::AgentToolResult;
use ocean_runtime::ToolProgress;
use serde_json::{json, Value};

use super::{applies, LspTool, Symbol};
use crate::client::{rename_params, uri_for, LspClient};
use crate::workspace_edit::{edited_files, outside, to_save, Edited};

/// How often a server is asked until it has counted in the texts that are on the disk.
pub(super) const TRIES: usize = 3;
pub(super) const CHANGING: &str = "the files keep changing; try again";
const WILL_RENAME: &str = "/workspace/fileOperations/willRename";

impl LspTool {
    pub(super) async fn rename(
        &self,
        args: &Value,
        progress: &ToolProgress,
    ) -> Result<AgentToolResult, String> {
        let new_name = args["new_name"].as_str().ok_or("missing 'new_name'")?;
        let path = self.resolve_file(args, "file")?;
        let symbol = Symbol::of(args)?;
        let (client, doubt) = self.ready_for(&path).await?;
        refuse_doubt(args, &doubt)?;
        let params = |text: &str| {
            Ok(json!({
                "textDocument": { "uri": uri_for(&path) },
                "position": symbol.position(&path, text)?,
                "newName": new_name
            }))
        };
        let change = change(&client, "textDocument/rename", &path, params).await?;
        if change.is_empty() {
            return Err("server returned no rename edit (symbol not renameable here)".into());
        }
        if !applies(args) {
            let head = format!("rename preview → {new_name}");
            return Ok(preview(head, &change, &doubt));
        }
        let names: Vec<_> = change.iter().map(|file| file.name.clone()).collect();
        let answer = format!("renamed → {new_name}") + &applied(&change);
        let notes = save_all(to_save(change), progress).await?;
        for name in names {
            // The server's view of the file is now stale.
            let _ = client.saved(&name).await;
        }
        Ok(AgentToolResult::text(with_notes(answer, &notes)))
    }

    pub(super) async fn rename_file(
        &self,
        args: &Value,
        progress: &ToolProgress,
    ) -> Result<AgentToolResult, String> {
        let from = self.resolve_file(args, "file")?;
        let to = self.resolve_file(args, "new_file")?;
        let server = self.server_for(&from)?.0.name;
        if self.server_for(&to)?.0.name != server {
            return Err(format!("{server} does not own files like {}", to.display()));
        }
        let moved = Move::new(&from, &to).await?;
        let (client, doubt) = self.ready_for(&from).await?;
        if let Some(path) = moved
            .paths()
            .into_iter()
            .find(|path| !path.starts_with(&client.project))
        {
            return Err(outside(path, &client.project));
        }
        if !client.offers(WILL_RENAME) {
            return Err(format!(
                "nothing was moved: {server} cannot say which imports name a file. Move it with a \
                 command and change its imports yourself"
            ));
        }
        refuse_doubt(args, &doubt)?;
        let params = |_: &str| Ok(rename_params(&from, &to));
        let mut change = change(&client, "workspace/willRenameFiles", &from, params).await?;
        let no_imports = match change.is_empty() {
            true => format!(
                "\n({server} names no import to change. It may not say so when it cannot tell, for \
                 example for a move to another folder, so look for the old name yourself)"
            ),
            false => String::new(),
        };
        let (shown_from, shown_to) = (from.display(), to.display());
        if !applies(args) {
            let head = format!("rename_file preview: {shown_from} → {shown_to}{no_imports}");
            return Ok(preview(head, &change, &doubt));
        }
        for file in &mut change {
            if file.found.path() == moved.paths()[0] {
                file.name = to.clone();
            }
        }
        let names: Vec<_> = change.iter().map(|file| file.name.clone()).collect();
        let answer = format!("renamed {shown_from} → {shown_to}{no_imports}");
        let answer = answer + &format!("\n{shown_to}: moved from {shown_from}") + &applied(&change);
        let notes = save_all_and_move(to_save(change), Some(moved), progress).await?;
        // The server's view of the files is now stale.
        let _ = client.renamed(&from, &to).await;
        for name in names.iter().filter(|name| **name != to) {
            let _ = client.saved(name).await;
        }
        Ok(AgentToolResult::text(with_notes(answer, &notes)))
    }
}

/// What the server answers with, counted in the texts that the files have now. `params`
/// makes the question out of the text of `path`.
async fn change(
    client: &LspClient,
    method: &str,
    path: &Path,
    params: impl Fn(&str) -> Result<Value, String>,
) -> Result<Vec<Edited>, String> {
    let failed = |error| format!("{error:#}");
    for _ in 0..TRIES {
        let text = client.current(path).await.map_err(failed)?;
        let params = params(&text)?;
        let sent = client.sent();
        let edit = client.request(method, params).await?;
        let change = edited_files(&edit, &client.project).await?;
        let used = change.iter().map(Edited::counted_in);
        let used = used.chain([(path, &*text)]);
        if client.knew(&sent, used).await.map_err(failed)? {
            return Ok(change);
        }
    }
    Err(CHANGING.into())
}

fn refuse_doubt(args: &Value, doubt: &str) -> Result<(), String> {
    match applies(args) && !doubt.is_empty() {
        true => Err(format!(
            "nothing was renamed, because some places could be missing{doubt}"
        )),
        false => Ok(()),
    }
}

fn preview(head: String, change: &[Edited], doubt: &str) -> AgentToolResult {
    let files = change.iter().map(|file| {
        let name = file.name.display();
        format!("\n{name}: {} edit(s)", file.edits)
    });
    let files: String = files.collect();
    AgentToolResult::text(format!("{head}{files}\n(pass apply:true to write){doubt}"))
}

/// One line for each file. The record of a chat's edits reads them.
pub(super) fn applied(change: &[Edited]) -> String {
    let line = |file: &Edited| {
        let name = Path::display(&file.name);
        format!("\n{name}: {} edit(s) applied", file.edits)
    };
    change.iter().map(line).collect()
}
