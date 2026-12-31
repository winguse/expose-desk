//! Handshake and records. See `spec/protocol.md`.

use crate::proto::VERSION;
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM},
    agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256},
    digest, hkdf, hmac,
    rand::{SecureRandom, SystemRandom},
};

const PUBLIC_KEY_LEN: usize = 65;

/// Constant time. `secret` has 128 random bits, so a slow key derivation is not necessary.
pub fn check_viewer(secret: &str, th: &[u8; 32], proof: &[u8]) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hmac::verify(&key, &[b"viewer", &th[..]].concat(), proof).is_ok()
}

pub fn host_proof(secret: &str, th: &[u8; 32]) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, &[b"host", &th[..]].concat());
    tag.as_ref().to_vec()
}

/// One direction of the record layer.
pub struct Cipher {
    key: LessSafeKey,
    counter: u64,
}

impl Cipher {
    /// `key` has 32 bytes.
    pub(crate) fn new(key: &[u8]) -> Cipher {
        let key = UnboundKey::new(&AES_256_GCM, key).expect("key has 32 bytes");
        Cipher {
            key: LessSafeKey::new(key),
            counter: 0,
        }
    }

    fn nonce(&mut self) -> Nonce {
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter += 1;
        Nonce::assume_unique_for_key(nonce)
    }

    pub fn seal(&mut self, mut record: Vec<u8>) -> Vec<u8> {
        let nonce = self.nonce();
        self.key
            .seal_in_place_append_tag(nonce, Aad::empty(), &mut record)
            .expect("record is smaller than the AES-GCM limit");
        record
    }

    pub fn open(&mut self, mut record: Vec<u8>) -> Option<Vec<u8>> {
        let nonce = self.nonce();
        let len = self
            .key
            .open_in_place(nonce, Aad::empty(), &mut record)
            .ok()?
            .len();
        record.truncate(len);
        Some(record)
    }
}

pub struct Handshake {
    pub reply: Vec<u8>,
    pub th: [u8; 32],
    pub from_viewer: Cipher,
    pub to_viewer: Cipher,
}

/// Answers handshake message 1. `None` if it is not valid.
pub fn accept(message1: &[u8]) -> Option<Handshake> {
    let (&VERSION, viewer_pub) = message1.split_first()? else {
        return None;
    };
    if viewer_pub.len() != PUBLIC_KEY_LEN {
        return None;
    }
    let private = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).ok()?;
    let public = private.compute_public_key().ok()?;
    let reply = [&[VERSION], public.as_ref()].concat();

    let mut hash = digest::Context::new(&digest::SHA256);
    hash.update(message1);
    hash.update(&reply);
    let mut th = [0; 32];
    th.copy_from_slice(hash.finish().as_ref());

    let viewer_pub = UnparsedPublicKey::new(&ECDH_P256, viewer_pub);
    let okm = agree_ephemeral(private, &viewer_pub, |shared| derive(shared, &th)).ok()?;
    Some(Handshake {
        reply,
        th,
        from_viewer: Cipher::new(&okm[..32]),
        to_viewer: Cipher::new(&okm[32..]),
    })
}

/// `key_v2h || key_h2v`
fn derive(shared: &[u8], th: &[u8; 32]) -> [u8; 64] {
    struct Len;
    impl hkdf::KeyType for Len {
        fn len(&self) -> usize {
            64
        }
    }
    let mut okm = [0; 64];
    hkdf::Salt::new(hkdf::HKDF_SHA256, th)
        .extract(shared)
        .expand(&[b"expose-desk v1"], Len)
        .and_then(|okm_source| okm_source.fill(&mut okm))
        .expect("64 bytes is a valid HKDF length");
    okm
}

pub(crate) fn random(out: &mut [u8]) {
    SystemRandom::new()
        .fill(out)
        .expect("macOS random source works");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    // The expected values in these two tests come from Python hashlib and hmac.
    #[test]
    fn key_derivation_vector() {
        assert_eq!(
            hex(&derive(&[0x22; 32], &[0x11; 32])),
            "7d8ba3b3b7fdac3156534e0dae98e3f00d83f30e5a98527a9ce140042eb37a84\
             03ca0a6b04264fdac7aa95538b4f53242482880a3dc8d8050f385459ab727ab7"
        );
    }

    #[test]
    fn proof_needs_the_secret_and_the_transcript() {
        let th = [0x11; 32];
        let key = hmac::Key::new(hmac::HMAC_SHA256, b"secret");
        let proof = hmac::sign(&key, &[b"viewer", &th[..]].concat());
        assert!(check_viewer("secret", &th, proof.as_ref()));
        assert!(!check_viewer("secreT", &th, proof.as_ref()));
        assert!(!check_viewer("secret", &[0x12; 32], proof.as_ref()));
        assert!(!check_viewer("secret", &th, &host_proof("secret", &th)));
    }

    // NIST GCM test case 14: zero key, zero nonce, 16 zero bytes.
    #[test]
    fn record_vector() {
        assert_eq!(
            hex(&Cipher::new(&[0; 32]).seal(vec![0; 16])),
            "cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919"
        );
    }

    #[test]
    fn tampered_replayed_and_short_records_fail() {
        let (mut seal, key) = (Cipher::new(&[7; 32]), [7; 32]);
        let first = seal.seal(b"first".to_vec());
        let second = seal.seal(b"second".to_vec());

        let mut open = Cipher::new(&key);
        assert_eq!(open.open(first.clone()).unwrap(), b"first");
        assert_eq!(open.open(second.clone()).unwrap(), b"second");
        assert!(open.open(second.clone()).is_none(), "replay");
        assert!(Cipher::new(&key).open(second).is_none(), "wrong order");
        assert!(Cipher::new(&key).open(vec![0; 15]).is_none(), "short");
        for i in 0..first.len() {
            let mut bad = first.clone();
            bad[i] ^= 1;
            assert!(Cipher::new(&key).open(bad).is_none(), "byte {i}");
        }
    }

    #[test]
    fn bad_first_message_is_rejected() {
        let private = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let public = private.compute_public_key().unwrap();
        let good = [&[VERSION], public.as_ref()].concat();
        assert!(accept(&good).is_some());
        assert!(accept(&[]).is_none());
        assert!(accept(&good[..65]).is_none());
        assert!(accept(&[&[1], &good[1..]].concat()).is_none());
        // Not a point on the curve.
        let mut bad = good;
        bad[40] ^= 1;
        assert!(accept(&bad).is_none());
    }
}
