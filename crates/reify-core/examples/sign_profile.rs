//! Sign a profile with a 32-byte private seed from a local file.
//! See COMMUNITY_PROFILES.md. Private seeds must never enter the repository.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use reify_core::profiles::registry::{FORMAT, MAX_PAYLOAD_BYTES, signing_message};
use serde_json::json;
use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
    process::ExitCode,
};

fn read(path: &Path, limit: usize) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err("input exceeds its size limit".into());
    }
    Ok(bytes)
}
fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [seed_path, key_id, payload_path, output_path] = args.as_slice() else {
        return Err(
            "usage: sign_profile <32-byte-seed-file> <key-id> <profile.json> <new-envelope.json>"
                .into(),
        );
    };
    let key_id = key_id.to_str().ok_or("key-id must be UTF-8")?;
    let seed: [u8; 32] = read(Path::new(seed_path), 32)?
        .try_into()
        .map_err(|_| "private seed must contain exactly 32 bytes")?;
    let key = SigningKey::from_bytes(&seed);
    let payload = read(Path::new(payload_path), MAX_PAYLOAD_BYTES)?;
    let message = signing_message(key_id, &payload)?;
    let envelope = json!({"format":FORMAT,"key_id":key_id,"payload":STANDARD.encode(&payload),
        "signature":STANDARD.encode(key.sign(&message).to_bytes())});
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(output_path)?;
    file.write_all(&serde_json::to_vec_pretty(&envelope)?)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    // Public material only. Domain/origin authorization is a separate local decision.
    writeln!(
        std::io::stdout().lock(),
        "{}",
        json!({"key_id":key_id,"public_key":STANDARD.encode(key.verifying_key().to_bytes())})
    )?;
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sign_profile: {error}");
            ExitCode::FAILURE
        }
    }
}
