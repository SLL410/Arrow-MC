use super::*;

// ---------------------------------------------------------------------------
// AES-128-CFB8 Stream Cipher (zero per-packet heap allocation)
// ---------------------------------------------------------------------------

pub(super) type Aes128Cfb8Enc = cfb8::Encryptor<Aes128>;
pub(super) type Aes128Cfb8Dec = cfb8::Decryptor<Aes128>;

/// Outbound half of the Minecraft AES-128-CFB8 stream cipher.
pub struct PacketEncryptor {
    inner: Aes128Cfb8Enc,
}

impl PacketEncryptor {
    /// Initializes AES-128-CFB8 using the 16-byte shared secret as both key and IV.
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            inner: Aes128Cfb8Enc::new(shared_secret.into(), shared_secret.into()),
        }
    }

    /// Encrypts `data` in-place, preserving CFB8 shift-register state across packets.
    #[inline]
    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            self.inner
                .encrypt_block_mut(std::array::from_mut(byte).into());
        }
    }

    /// Encrypts `plaintext` into a caller-provided reusable `scratch` buffer.
    ///
    /// Clears `scratch` while preserving its capacity, causing **zero heap allocations**
    /// once `scratch` has reached steady-state capacity.
    #[inline]
    pub fn encrypt_into<'a>(&mut self, plaintext: &[u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        scratch.clear();
        scratch.extend_from_slice(plaintext);
        self.encrypt_in_place(scratch.as_mut_slice());
        scratch.as_slice()
    }

    /// Appends `plaintext` to `scratch` and encrypts only the newly appended region in-place.
    ///
    /// Ideal for batching multiple shared `EncodedPacket` (`Bytes`) buffers into a single
    /// encrypted outbound flush buffer per tick with zero per-packet heap allocations.
    #[inline]
    pub fn encrypt_append(&mut self, plaintext: &[u8], scratch: &mut Vec<u8>) {
        let start = scratch.len();
        scratch.extend_from_slice(plaintext);
        self.encrypt_in_place(&mut scratch[start..]);
    }
}

/// Inbound half of the Minecraft AES-128-CFB8 stream cipher.
pub struct PacketDecryptor {
    inner: Aes128Cfb8Dec,
}

impl PacketDecryptor {
    /// Initializes AES-128-CFB8 using the 16-byte shared secret as both key and IV.
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            inner: Aes128Cfb8Dec::new(shared_secret.into(), shared_secret.into()),
        }
    }

    /// Decrypts `data` in-place, preserving CFB8 shift-register state across packets.
    #[inline]
    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            self.inner
                .decrypt_block_mut(std::array::from_mut(byte).into());
        }
    }

    /// Decrypts `ciphertext` into a caller-provided reusable `scratch` buffer with
    /// zero per-packet allocations once capacity is warmed up.
    #[inline]
    pub fn decrypt_into<'a>(&mut self, ciphertext: &[u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        scratch.clear();
        scratch.extend_from_slice(ciphertext);
        self.decrypt_in_place(scratch.as_mut_slice());
        scratch.as_slice()
    }
}

/// Paired AES-128-CFB8 stream cipher supporting both unified use and `.split()`
/// for separate Tokio reader/writer tasks.
pub struct StreamCipher {
    encryptor: PacketEncryptor,
    decryptor: PacketDecryptor,
}

impl StreamCipher {
    /// Creates an AES-128-CFB8 encryptor/decryptor pair from the 16-byte shared secret.
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            encryptor: PacketEncryptor::new(shared_secret),
            decryptor: PacketDecryptor::new(shared_secret),
        }
    }

    /// Splits into independent owned encryptor (writer task) and decryptor (reader task).
    #[inline]
    pub fn split(self) -> (PacketEncryptor, PacketDecryptor) {
        (self.encryptor, self.decryptor)
    }

    #[inline]
    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        self.encryptor.encrypt_in_place(data);
    }

    #[inline]
    pub fn encrypt_into<'a>(&mut self, plaintext: &[u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        self.encryptor.encrypt_into(plaintext, scratch)
    }

    #[inline]
    pub fn encrypt_append(&mut self, plaintext: &[u8], scratch: &mut Vec<u8>) {
        self.encryptor.encrypt_append(plaintext, scratch);
    }

    #[inline]
    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        self.decryptor.decrypt_in_place(data);
    }

    #[inline]
    pub fn decrypt_into<'a>(&mut self, ciphertext: &[u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        self.decryptor.decrypt_into(ciphertext, scratch)
    }
}
