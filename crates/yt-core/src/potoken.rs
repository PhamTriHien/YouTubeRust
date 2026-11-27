use base64::Engine;
use rand::Rng;
use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoToken {
    pub raw: Vec<u8>,
}

impl PoToken {
    pub fn to_websafe_base64(&self) -> String {
        base64::engine::general_purpose::URL_SAFE.encode(&self.raw)
    }
}

pub trait PoTokenProvider: Send + Sync {
    fn mint_token<'a>(
        &'a self,
        content_binding: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<PoToken>> + Send + 'a>>;
}

#[derive(Debug, Default)]
pub struct ColdStartPoTokenProvider;

impl PoTokenProvider for ColdStartPoTokenProvider {
    fn mint_token<'a>(
        &'a self,
        content_binding: &'a str,
    ) -> Pin<Box<dyn Future<Output = Option<PoToken>> + Send + 'a>> {
        let binding = content_binding.to_string();
        Box::pin(async move {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as u32)
                .unwrap_or(0);
            Some(create_cold_start_token(&binding, now))
        })
    }
}

pub fn create_cold_start_token(content_binding: &str, timestamp_secs: u32) -> PoToken {
    let mut rng = rand::rng();
    let k0: u8 = rng.random();
    let k1: u8 = rng.random();
    create_cold_start_token_with_keys(content_binding, timestamp_secs, 1, [k0, k1])
}

pub fn create_cold_start_token_with_keys(
    content_binding: &str,
    timestamp_secs: u32,
    client_state: u8,
    keys: [u8; 2],
) -> PoToken {
    let binding_bytes = content_binding.as_bytes();
    let ts_bytes = timestamp_secs.to_be_bytes();
    let payload_len = 8 + binding_bytes.len();
    let mut packet = Vec::with_capacity(2 + payload_len);
    packet.push(34);
    packet.push(payload_len.min(u8::MAX as usize) as u8);
    packet.push(keys[0]);
    packet.push(keys[1]);
    packet.push(0);
    packet.push(client_state);
    packet.extend_from_slice(&ts_bytes);
    packet.extend_from_slice(binding_bytes);

    let payload = &mut packet[2..];
    for i in 2..payload.len() {
        payload[i] ^= keys[i % 2];
    }

    PoToken { raw: packet }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_start_packet_roundtrip() {
        let tok = create_cold_start_token_with_keys("dQw4w9WgXcQ", 1_700_000_000, 1, [0xAA, 0x55]);
        assert_eq!(tok.raw[0], 34);
        assert_eq!(tok.raw[1] as usize, tok.raw.len() - 2);
        let keys = [tok.raw[2], tok.raw[3]];
        let mut decoded = tok.raw[2..].to_vec();
        for i in 2..decoded.len() {
            decoded[i] ^= keys[i % 2];
        }
        assert_eq!(decoded[2], 0);
        assert_eq!(decoded[3], 1);
        assert_eq!(u32::from_be_bytes([decoded[4], decoded[5], decoded[6], decoded[7]]), 1_700_000_000);
        assert_eq!(std::str::from_utf8(&decoded[8..]).unwrap(), "dQw4w9WgXcQ");
        assert!(!tok.to_websafe_base64().contains('+'));
        assert!(!tok.to_websafe_base64().contains('/'));
    }
}
