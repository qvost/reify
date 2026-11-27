//! Shared public test-only publisher fixtures; these seeds are NOT trusted defaults.
#![allow(dead_code)]
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use ed25519_dalek::{Signer, SigningKey};
use reify_core::profiles::registry::{FORMAT, signing_message};
use serde_json::{Value, json};

pub const KEY_ID: &str = "fixture-2026";
pub fn key() -> SigningKey {
    SigningKey::from_bytes(&[47; 32])
}
pub fn clock() -> DateTime<Utc> {
    DateTime::from_timestamp(1_795_737_600, 0).unwrap()
}
pub fn payload(domain: &str, origin: &str, now: DateTime<Utc>) -> Value {
    json!({"version":1, "domain":domain, "revision":1, "issued_at":now.timestamp()-60,
    "expires_at":now.timestamp()+3600, "name":"Fixture Catalog", "description":"Explicit signed HTTP fixture plans.",
    "tools":[
        {"name":"search_items","description":"Search public items.","method":"GET",
            "endpoint":format!("{origin}/v1/search?format=json"),"keywords":["search","find"],
            "parameters":[
                {"name":"q","type":"string","description":"Search words.","required":true,"binding":{"in":"query","name":"query"}},
                {"name":"limit","type":"integer","description":"Result count.","required":false,"binding":{"in":"query","name":"limit"}}
            ]},
        {"name":"get_item","description":"Look up one item.","method":"GET",
            "endpoint":format!("{origin}/v1/items/{{id}}"),"keywords":["item","lookup"],
            "parameters":[{"name":"id","type":"string","description":"Item identifier.","required":true,"binding":{"in":"path"}}]},
        {"name":"create_item","description":"Create an item.","method":"POST",
            "endpoint":format!("{origin}/v1/items"),"keywords":["create","item"],
            "body_template":{"name":"{name}","enabled":"{enabled}"},
            "parameters":[
                {"name":"name","type":"string","description":"New name.","required":true,"binding":{"in":"body"}},
                {"name":"enabled","type":"boolean","description":"Whether enabled.","required":true,"binding":{"in":"body"}}
            ]}
    ]})
}
pub fn trust_json(domains: &[&str], origins: &[&str]) -> Value {
    json!({"version":1,"keys":[{"key_id":KEY_ID,"public_key":STANDARD.encode(key().verifying_key().to_bytes()),"domains":domains,"origins":origins}]})
}
pub fn sign_bytes(payload: &[u8], key_id: &str, key: &SigningKey) -> Vec<u8> {
    serde_json::to_vec(&json!({"format":FORMAT,"key_id":key_id,"payload":STANDARD.encode(payload),
        "signature":STANDARD.encode(key.sign(&signing_message(key_id,payload).unwrap()).to_bytes())})).unwrap()
}
pub fn sign(payload: &Value) -> Vec<u8> {
    sign_bytes(&serde_json::to_vec(payload).unwrap(), KEY_ID, &key())
}
