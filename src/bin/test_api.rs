use futures::StreamExt;
use rayucode::message::{ContentBlock, Message, ToolDefinition};
use rayucode::provider::Provider;
use rayucode_provider_rayu_runtime::RayuProvider;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    println!("Testing Rayu hosted provider (Rayu account OAuth or RAYU_API_KEY)...");
    let provider = RayuProvider::new();

    let messages = vec![Message {
        role: rayucode::message::Role::User,
        content: vec![ContentBlock::Text {
            text: "Say hello in exactly 5 words.".to_string(),
            cache_control: None,
        }],
        timestamp: None,
        tool_duration_ms: None,
    }];

    let tools: Vec<ToolDefinition> = vec![];
    let system = "You are a helpful assistant.";

    println!("Sending request...");
    let mut stream = provider.complete(&messages, &tools, system, None).await?;

    println!("Response:");
    while let Some(event) = stream.next().await {
        match event {
            Ok(e) => print!("{:?} ", e),
            Err(e) => eprintln!("Error: {}", e),
        }
    }
    println!("\nDone!");

    Ok(())
}
