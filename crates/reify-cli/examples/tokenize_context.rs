//! Exact ordinary-encoding counts for the separate actual-MCP comparison.
use std::io::{self, Read};

const MAX_BYTES: u64 = 32 * 1024 * 1024;
const ENCODER: &str = "tiktoken-rs=0.12.1/cl100k_base/ordinary";

fn count(reader: impl Read) -> Result<serde_json::Value, &'static str> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read bounded input")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("input exceeds 32 MiB");
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "input is not UTF-8")?;
    let encoder = tiktoken_rs::cl100k_base().map_err(|_| "cannot initialize encoder")?;
    Ok(serde_json::json!({
        "encoder": ENCODER,
        "utf8_bytes": bytes.len(),
        "tokens": encoder.encode_ordinary(text).len(),
    }))
}

fn main() -> std::process::ExitCode {
    match count(io::stdin().lock()) {
        Ok(result) => {
            println!("{result}");
            std::process::ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_ordinary_encoding_includes_special_spellings_and_unicode() {
        let text = "hello <|endoftext|> café 🦀";
        let result = count(text.as_bytes()).unwrap();
        let encoder = tiktoken_rs::cl100k_base().unwrap();
        assert_eq!(result["encoder"], ENCODER);
        assert_eq!(result["utf8_bytes"], text.len());
        assert_eq!(result["tokens"], encoder.encode_ordinary(text).len());
        assert!(result.get("text").is_none());
    }

    #[test]
    fn invalid_or_oversized_input_never_echoes_bytes() {
        assert_eq!(count(&[0xff][..]).unwrap_err(), "input is not UTF-8");
        let reader = io::repeat(b'x').take(MAX_BYTES + 1);
        assert_eq!(count(reader).unwrap_err(), "input exceeds 32 MiB");
    }
}
