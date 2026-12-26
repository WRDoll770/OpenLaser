//! The side of the assistant: speaks the protocol on stdin and stdout.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::Value;

use crate::listener::ask;
use crate::tools::tools;
use crate::venue::PICTURE;

const INSTRUCTIONS: &str = "Controls OpenLaser, an app for laser shows. Songs have laser cues on a \
    timeline that is counted in beats. Songs come from audio files on the user's computer, see \
    find_audio_files and import_songs, and can be played into each other with create_mix. Every edit can be undone by the user in the app. \
    To rebuild a scene from a picture, estimate where the camera and the lasers of the picture \
    are, add_interface for every group of lasers that shows something of its own, place_lasers, \
    find or create the shapes of the beams, and compare view_scene, with a camera like that of \
    the picture and the shapes as looks, with the picture until both match. The lasers \
    can only be armed by the user, by hand; never ask for a way around that.";

/// A picture goes to the assistant as an image, everything else as text.
fn blocks(mut answer: Value) -> Vec<ContentBlock> {
    let picture = answer.as_object_mut().and_then(|a| a.remove(PICTURE));
    let mut blocks = vec![ContentBlock::text(answer.to_string())];
    if let Some(Value::String(png)) = picture {
        blocks.insert(0, ContentBlock::image(png, "image/png"));
    }
    blocks
}

struct Helper {
    file: PathBuf,
}

impl ServerHandler for Helper {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new("OpenLaser", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = tools().into_iter().map(|tool| {
            let schema = match tool.schema {
                Value::Object(schema) => schema,
                _ => Default::default(),
            };
            Tool::new(tool.name, tool.description, Arc::new(schema))
                .with_annotations(ToolAnnotations::new().read_only(tool.read_only))
        });
        Ok(ListToolsResult::with_all_items(tools.collect()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let file = self.file.clone();
        let arguments = request.arguments.map_or(Value::Null, Value::Object);
        let tool = request.name;
        let asked = tokio::task::spawn_blocking(move || ask(&file, &tool, arguments)).await;
        let result = match asked {
            Ok(Ok(answer)) => CallToolResult::success(blocks(answer)),
            Ok(Err(reason)) => CallToolResult::error(vec![ContentBlock::text(reason)]),
            Err(error) => return Err(ErrorData::internal_error(error.to_string(), None)),
        };
        Ok(result.into())
    }
}

/// Serves one assistant until it closes the connection. `file` is the one given
/// to [`crate::Listener::start`].
pub fn run_helper(file: &Path) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let result = runtime.block_on(serve(file, rmcp::transport::stdio()));
    // Reading from stdin cannot be interrupted.
    runtime.shutdown_background();
    result
}

async fn serve<R, W>(file: &Path, transport: (R, W)) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Send + Unpin + 'static,
    W: tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    let helper = Helper {
        file: file.to_owned(),
    };
    let service = helper.serve(transport).await.map_err(|e| e.to_string())?;
    service.waiting().await.map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, split};

    use super::*;

    /// Sends the messages one after the other and returns the answers.
    async fn talk(messages: &[Value]) -> Vec<Value> {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let server =
            tokio::spawn(
                async move { serve(Path::new("/nowhere/address.json"), split(theirs)).await },
            );
        let (read, mut write) = split(ours);
        let mut lines = BufReader::new(read).lines();
        let mut answers = Vec::new();
        for message in messages {
            write
                .write_all(format!("{message}\n").as_bytes())
                .await
                .unwrap();
            if message.get("id").is_some() {
                let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line());
                let line = line.await.unwrap().unwrap().unwrap();
                let answer: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(answer["id"], message["id"]);
                assert!(answer.get("error").is_none(), "{answer}");
                answers.push(answer["result"].clone());
            }
        }
        write.shutdown().await.unwrap();
        drop((write, lines));
        server.await.unwrap().unwrap();
        answers
    }

    fn check(tools: &Value, call: &Value) {
        let names = tools["tools"].as_array().unwrap().iter();
        let names: Vec<_> = names.map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"add_laser_cue"), "{names:?}");
        assert!(!names.iter().any(|n| n.contains("arm")), "{names:?}");
        assert_eq!(call["isError"], true);
        let text = call["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("not running"), "{text}");
    }

    #[test]
    fn pictures_are_sent_as_images() {
        let sent = blocks(json!({PICTURE: "aGk=", "lasers": []}));
        let sent = serde_json::to_value(sent).unwrap();
        assert_eq!(sent[0]["type"], "image");
        assert_eq!(sent[0]["data"], "aGk=");
        assert_eq!(sent[0]["mimeType"], "image/png");
        assert_eq!(sent[1]["text"], r#"{"lasers":[]}"#);
        assert_eq!(blocks(json!({"x": 1})).len(), 1);
    }

    /// Most assistants still greet the server first.
    #[tokio::test]
    async fn talks_to_assistants_with_a_greeting() {
        let answers = talk(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"},
            }}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                   "params": {"name": "list_songs", "arguments": {}}}),
        ])
        .await;
        assert_eq!(answers[0]["protocolVersion"], "2025-06-18");
        check(&answers[1], &answers[2]);
    }

    /// Since 2026-07-28 every request stands for itself.
    #[tokio::test]
    async fn talks_to_assistants_without_a_greeting() {
        let meta = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
        });
        let answers = talk(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover",
                   "params": {"_meta": meta}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {"_meta": meta}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                   "params": {"name": "list_songs", "arguments": {}, "_meta": meta}}),
        ])
        .await;
        check(&answers[1], &answers[2]);
    }
}
