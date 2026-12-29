//! Connection encryption (`StreamCryptoUtils.getCipher`: AES/CFB8/NoPadding) and MD5
//! name-based UUIDs for offline-mode profiles (UUIDUtil.createOfflinePlayerUUID). Only the
//! AES forward cipher is needed: CFB8 encrypts the shift register in both directions. The
//! 26.4 key exchange is [`crate::x25519`].

mod blocks;
pub use blocks::Blocks as Aes128;
use blocks::LANES;

/// AES/CFB8 stream state for one direction of a connection.
#[derive(Clone)]
pub struct Cfb8 {
    aes: Aes128,
    /// The last 16 ciphertext bytes (the IV before any).
    register: [u8; 16],
}
impl Cfb8 {
    pub fn new(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Self {
            aes: Aes128::new(key),
            register: *iv,
        }
    }
    /// Each byte's keystream is the encrypted register, which holds the
    /// ciphertext before it: encryption goes one byte at a time.
    pub fn encrypt(&mut self, data: &mut [u8]) {
        self.aes.cfb8_encrypt(&mut self.register, data);
    }
    /// Decryption knows every ciphertext byte up front, so the registers of
    /// [`LANES`] bytes in a row are known together and encrypted at once.
    pub fn decrypt(&mut self, data: &mut [u8]) {
        for run in data.chunks_mut(LANES) {
            // The register, then this run's ciphertext: byte i's register
            // is window[i..i + 16].
            let mut window = [0u8; 16 + LANES];
            window[..16].copy_from_slice(&self.register);
            window[16..16 + run.len()].copy_from_slice(run);
            let mut blocks: [[u8; 16]; LANES] =
                std::array::from_fn(|i| window[i..i + 16].try_into().unwrap());
            self.aes.encrypt_lanes(&mut blocks);
            for (b, k) in run.iter_mut().zip(&blocks) {
                *b ^= k[0];
            }
            self.register
                .copy_from_slice(&window[run.len()..run.len() + 16]);
        }
    }
}

/// Fill `out` with the operating system's cryptographic randomness.
pub fn random_bytes(out: &mut [u8]) -> crate::Result<()> {
    getrandom::fill(out).map_err(|e| crate::Error::new(format!("No secure random source: {e}")))
}

pub use sunrise_core::md5::{md5, offline_uuid};

/// The canonical 8-4-4-4-12 form.
pub fn uuid_string(u: u128) -> String {
    let h = format!("{u:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn aes128_fips197_vector() {
        let key: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let mut block: [u8; 16] = hex("00112233445566778899aabbccddeeff").try_into().unwrap();
        Aes128::new(&key).encrypt_block(&mut block);
        assert_eq!(block.to_vec(), hex("69c4e0d86a7b0430d8cdb78070b4c55a"));
    }

    #[test]
    fn cfb8_nist_sp800_38a_vector() {
        let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
        let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let plain = hex("6bc1bee22e409f96e93d7e117393172aae2d");
        let expected = hex("3b79424c9c0dd436bace9e0ed4586a4f32b9");
        let mut data = plain.clone();
        // Split across calls: the stream state carries over.
        let mut enc = Cfb8::new(&key, &iv);
        let (a, b) = data.split_at_mut(5);
        enc.encrypt(a);
        enc.encrypt(b);
        assert_eq!(data, expected);
        let mut dec = Cfb8::new(&key, &iv);
        dec.decrypt(&mut data);
        assert_eq!(data, plain);
    }

    /// Bytes from a fixed xorshift: the same every run.
    fn noise(n: usize, mut seed: u64) -> Vec<u8> {
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect()
    }

    #[test]
    fn lanes_match_single_blocks_and_the_aes_crate() {
        use aes::cipher::{BlockEncrypt, KeyInit};
        let key: [u8; 16] = noise(16, 1).try_into().unwrap();
        let aes = Aes128::new(&key);
        let reference = aes::Aes128::new(&key.into());
        let mut lanes: [[u8; 16]; LANES] =
            std::array::from_fn(|i| noise(16, 7 + i as u64).try_into().unwrap());
        let inputs = lanes;
        aes.encrypt_lanes(&mut lanes);
        for (input, out) in inputs.iter().zip(&lanes) {
            let mut one = *input;
            aes.encrypt_block(&mut one);
            assert_eq!(&one, out);
            let mut expected = aes::Block::from(*input);
            reference.encrypt_block(&mut expected);
            assert_eq!(out[..], expected[..]);
        }
    }

    /// Decryption in runs of [`LANES`] gives what the one-byte-at-a-time
    /// definition gives, however the stream is cut into reads.
    #[test]
    fn cfb8_decrypts_like_the_byte_by_byte_definition() {
        let key: [u8; 16] = noise(16, 3).try_into().unwrap();
        let iv: [u8; 16] = noise(16, 4).try_into().unwrap();
        let plain = noise(5000, 5);
        let mut cipher = plain.clone();
        Cfb8::new(&key, &iv).encrypt(&mut cipher);
        // The definition: P[i] = C[i] ^ E(register)[0], register += C[i].
        let aes = Aes128::new(&key);
        let mut register = iv;
        let expected: Vec<u8> = cipher
            .iter()
            .map(|&c| {
                let mut block = register;
                aes.encrypt_block(&mut block);
                register.copy_within(1.., 0);
                register[15] = c;
                c ^ block[0]
            })
            .collect();
        assert_eq!(expected, plain);
        for cuts in [
            &[5000][..],
            &[1, 7, 8, 9, 15, 16, 17, 1000, 3927],
            &[3, 4997],
        ] {
            let mut data = cipher.clone();
            let mut dec = Cfb8::new(&key, &iv);
            let mut rest = &mut data[..];
            for &n in cuts {
                let (head, tail) = rest.split_at_mut(n);
                dec.decrypt(head);
                rest = tail;
            }
            assert!(rest.is_empty());
            assert_eq!(data, plain, "cuts {cuts:?}");
        }
    }

    #[test]
    fn md5_and_offline_uuids() {
        assert_eq!(md5(b"").to_vec(), hex("d41d8cd98f00b204e9800998ecf8427e"));
        assert_eq!(
            md5(b"abc").to_vec(),
            hex("900150983cd24fb0d6963f7d28e17f72")
        );
        assert_eq!(
            md5(&[b'a'; 100]).to_vec(),
            hex("36a92cc94a9e0fa21f625f8bfb007adf")
        );
        assert_eq!(
            uuid_string(offline_uuid("Notch")),
            "b50ad385-829d-3141-a216-7e7d7539ba7f"
        );
    }
}
