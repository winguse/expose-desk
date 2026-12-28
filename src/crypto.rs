//! Handshake and records. See `spec/protocol.md`.

use crate::proto::VERSION;
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM},
    agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256},
    digest, hkdf, hmac, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use std::num::NonZeroU32;

const ITERATIONS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
const PUBLIC_KEY_LEN: usize = 65;

/// The password, as the salt and the slow key that the spec calls `pw_key`.
#[derive(Clone)]
pub struct Auth {
    salt: [u8; 16],
    key: hmac::Key,
}

impl Auth {
    /// Slow: do not call it on the network thread.
    pub fn new(password: &str) -> Auth {
        let mut salt = [0; 16];
        random(&mut salt);
        Auth::with_salt(password, salt)
    }

    /// The same salt with a different password. Slow, as `new`.
    pub fn with_password(&self, password: &str) -> Auth {
        Auth::with_salt(password, self.salt)
    }

    fn with_salt(password: &str, salt: [u8; 16]) -> Auth {
        let mut key = [0; 32];
        let algorithm = pbkdf2::PBKDF2_HMAC_SHA256;
        pbkdf2::derive(algorithm, ITERATIONS, &salt, password.as_bytes(), &mut key);
        let key = hmac::Key::new(hmac::HMAC_SHA256, &key);
        Auth { salt, key }
    }

    /// Constant time.
    pub fn check_viewer(&self, th: &[u8; 32], proof: &[u8]) -> bool {
        hmac::verify(&self.key, &[b"viewer", &th[..]].concat(), proof).is_ok()
    }

    pub fn host_proof(&self, th: &[u8; 32]) -> Vec<u8> {
        let tag = hmac::sign(&self.key, &[b"host", &th[..]].concat());
        tag.as_ref().to_vec()
    }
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
pub fn accept(message1: &[u8], auth: &Auth) -> Option<Handshake> {
    let (&VERSION, viewer_pub) = message1.split_first()? else {
        return None;
    };
    if viewer_pub.len() != PUBLIC_KEY_LEN {
        return None;
    }
    let private = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).ok()?;
    let public = private.compute_public_key().ok()?;
    let reply = [&[VERSION], public.as_ref(), &auth.salt].concat();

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
    fn password_vector_and_wrong_password() {
        let salt = std::array::from_fn(|i| i as u8);
        let auth = Auth::with_salt("correct horse battery", salt);
        let th = [0x11; 32];
        assert_eq!(
            hex(&auth.host_proof(&th)),
            "709afec1f9e3af2a53e2581a3a79ee412865ea4b44aa93f67af3879fd9decf52"
        );
        let proof = [
            0x4b, 0xd9, 0x8a, 0x25, 0x5d, 0xa1, 0xed, 0x8c, 0xa6, 0xf8, 0x25, 0x18, 0x43, 0x45,
            0x37, 0xdc, 0xf7, 0x60, 0xdf, 0xcd, 0x84, 0xb8, 0x68, 0xdf, 0xc5, 0xce, 0x84, 0x03,
            0x2b, 0x17, 0x2d, 0x25,
        ];
        assert!(auth.check_viewer(&th, &proof));
        assert!(!auth.check_viewer(&[0x12; 32], &proof));
        assert!(!auth.check_viewer(&th, &auth.host_proof(&th)));
        assert!(!Auth::with_salt("correct horse batterz", salt).check_viewer(&th, &proof));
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
        let auth = Auth {
            salt: [0; 16],
            key: hmac::Key::new(hmac::HMAC_SHA256, &[0; 32]),
        };
        let private = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let public = private.compute_public_key().unwrap();
        let good = [&[VERSION], public.as_ref()].concat();
        assert!(accept(&good, &auth).is_some());
        assert!(accept(&[], &auth).is_none());
        assert!(accept(&good[..65], &auth).is_none());
        assert!(accept(&[&[2], &good[1..]].concat(), &auth).is_none());
        // Not a point on the curve.
        let mut bad = good;
        bad[40] ^= 1;
        assert!(accept(&bad, &auth).is_none());
    }
}
