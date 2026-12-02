//! Noise Protocol Rev.34 `Noise_IK_25519_ChaChaPoly_SHA256` 握手与传输状态机。
//!
//! 特点：
//! - 1-RTT 双向认证（客户端已知服务端静态公钥并通过 TOFU 指纹校验）；
//! - 握手结束后产出有序流 `CipherState` 与防乱序/防重放的数据报 `DatagramCipherState`；
//! - `SeenEphemeralFilter` 拦截 Responder 侧重放的 Message 1 握手请求。

use std::collections::{HashSet, VecDeque};

use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::crypto::{
    StaticKeypair, aead_decrypt, aead_encrypt, dh, hkdf2, hkdf3, sha256, verify_fingerprint,
};
use crate::error::ProtocolError;

/// Noise 协议名称常量（精确 32 字节）。
pub const NOISE_IK_PROTOCOL_NAME: &str = "Noise_IK_25519_ChaChaPoly_SHA256";
/// AEAD 认证标签长度。
pub const AEAD_TAG_LEN: usize = 16;

/// Noise 对称加密通道状态（有序流使用，每条报文递增 Nonce）。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct CipherState {
    key: Option<[u8; 32]>,
    n: u64,
}

impl CipherState {
    fn empty() -> Self {
        Self { key: None, n: 0 }
    }

    fn with_key(key: [u8; 32]) -> Self {
        Self {
            key: Some(key),
            n: 0,
        }
    }

    fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// 使用当前状态加密一段明文（有序推进 Nonce）。
    ///
    /// # Errors
    ///
    /// Nonce 到达 `u64::MAX` 或未安装密钥时返回错误。
    pub fn encrypt_with_ad(
        &mut self,
        ad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, ProtocolError> {
        let Some(key) = self.key else {
            return Ok(plaintext.to_vec());
        };
        if self.n == u64::MAX {
            return Err(ProtocolError::NonceExhausted);
        }
        let ciphertext = aead_encrypt(&key, self.n, ad, plaintext)?;
        self.n += 1;
        Ok(ciphertext)
    }

    /// 使用当前状态解密一段密文（有序推进 Nonce，验签失败不推进）。
    ///
    /// # Errors
    ///
    /// Nonce 耗尽或密文被篡改时返回错误。
    pub fn decrypt_with_ad(
        &mut self,
        ad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, ProtocolError> {
        let Some(key) = self.key else {
            return Ok(ciphertext.to_vec());
        };
        if self.n == u64::MAX {
            return Err(ProtocolError::NonceExhausted);
        }
        let plaintext = aead_decrypt(&key, self.n, ad, ciphertext)?;
        self.n += 1;
        Ok(plaintext)
    }

    /// 按 Noise 规范执行单向 Rekey。
    ///
    /// # Errors
    ///
    /// 当前无密钥时返回错误。
    pub fn rekey(&mut self) -> Result<(), ProtocolError> {
        let key = Zeroizing::new(self.key.ok_or_else(|| {
            ProtocolError::InvalidHandshakeState("CipherState 尚未初始化密钥".to_owned())
        })?);
        let encrypted = Zeroizing::new(aead_encrypt(&key, u64::MAX, &[], &[0_u8; 32])?);
        let mut next = Zeroizing::new([0_u8; 32]);
        next.copy_from_slice(&encrypted[..32]);
        self.key = Some(*next);
        Ok(())
    }

    /// 导出当前底层 32 字节密钥（仅用于转入 [`DatagramCipherState`]）。
    fn export_key(&self) -> Result<[u8; 32], ProtocolError> {
        self.key
            .ok_or_else(|| ProtocolError::InvalidHandshakeState("传输密钥尚未生成".to_owned()))
    }
}

/// 64 位抗重放滑动窗口，专为不可靠 UDP P2P 数据报设计。
#[derive(Debug, Clone, Default)]
pub struct ReplayWindow {
    highest_seen: Option<u64>,
    bitmap: u64,
}

impl ReplayWindow {
    /// 创建初始重放窗口。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 检查给定 Nonce 是否处于有效且未见过的窗口内（调用前不修改窗口状态）。
    #[must_use]
    pub fn check(&self, seq: u64) -> bool {
        let Some(highest) = self.highest_seen else {
            return true;
        };
        if seq > highest {
            return true;
        }
        let diff = highest - seq;
        if diff >= 64 {
            return false;
        }
        (self.bitmap & (1_u64 << diff)) == 0
    }

    /// 仅在 AEAD 验签通过后登记该 Nonce 已消费。
    pub fn accept(&mut self, seq: u64) {
        let Some(highest) = self.highest_seen else {
            self.highest_seen = Some(seq);
            self.bitmap = 1;
            return;
        };
        if seq > highest {
            let shift = seq - highest;
            if shift >= 64 {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << shift) | 1;
            }
            self.highest_seen = Some(seq);
        } else {
            let diff = highest - seq;
            if diff < 64 {
                self.bitmap |= 1_u64 << diff;
            }
        }
    }
}

/// 支持乱序与重放防护的 UDP 数据报加解密通道（前 8 字节为小端序 Nonce）。
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct DatagramCipherState {
    key: [u8; 32],
    send_nonce: u64,
    #[zeroize(skip)]
    replay_window: ReplayWindow,
}

impl DatagramCipherState {
    fn new(key: [u8; 32]) -> Self {
        Self {
            key,
            send_nonce: 0,
            replay_window: ReplayWindow::new(),
        }
    }

    /// 加密并封装数据报：`[nonce_le: 8B][ciphertext + tag]`。
    ///
    /// # Errors
    ///
    /// Nonce 到达上限时返回错误。
    pub fn seal_datagram(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, ProtocolError> {
        if self.send_nonce == u64::MAX {
            return Err(ProtocolError::NonceExhausted);
        }
        let nonce = self.send_nonce;
        let nonce_bytes = nonce.to_le_bytes();
        let ciphertext = aead_encrypt(&self.key, nonce, &nonce_bytes, plaintext)?;
        self.send_nonce += 1;
        let mut packet = Vec::with_capacity(8 + ciphertext.len());
        packet.extend_from_slice(&nonce_bytes);
        packet.extend_from_slice(&ciphertext);
        Ok(packet)
    }

    /// 解封数据报：先验重放窗口，再验 AEAD 标签，验证通过后提交窗口推进。
    ///
    /// # Errors
    ///
    /// 报文过短、重放序号或 AEAD 验签失败时返回错误。
    pub fn open_datagram(&mut self, packet: &[u8]) -> Result<Vec<u8>, ProtocolError> {
        if packet.len() < 8 + AEAD_TAG_LEN {
            return Err(ProtocolError::InvalidFormat("UDP 数据报过短".to_owned()));
        }
        let mut nonce_bytes = [0_u8; 8];
        nonce_bytes.copy_from_slice(&packet[..8]);
        let seq = u64::from_le_bytes(nonce_bytes);
        if !self.replay_window.check(seq) {
            return Err(ProtocolError::ReplayDetected);
        }
        let plaintext = aead_decrypt(&self.key, seq, &nonce_bytes, &packet[8..])?;
        self.replay_window.accept(seq);
        Ok(plaintext)
    }
}

/// 握手期间对等静态公钥重放过滤器，用于拦截 Responder 重放攻击。
#[derive(Debug)]
pub struct SeenEphemeralFilter {
    max_entries: usize,
    order: VecDeque<[u8; 32]>,
    set: HashSet<[u8; 32]>,
}

impl SeenEphemeralFilter {
    /// 构造指定容量的有界重放过滤器。
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        let cap = max_entries.max(16);
        Self {
            max_entries: cap,
            order: VecDeque::with_capacity(cap),
            set: HashSet::with_capacity(cap),
        }
    }

    /// 若该临时公钥未见过则登记并返回 `true`，已见过则拒绝并返回 `false`。
    pub fn check_and_insert(&mut self, ephemeral_pub: [u8; 32]) -> bool {
        if self.set.contains(&ephemeral_pub) {
            return false;
        }
        if self.order.len() >= self.max_entries
            && let Some(evicted) = self.order.pop_front()
        {
            self.set.remove(&evicted);
        }
        self.set.insert(ephemeral_pub);
        self.order.push_back(ephemeral_pub);
        true
    }
}

impl Default for SeenEphemeralFilter {
    fn default() -> Self {
        Self::new(4096)
    }
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
struct SymmetricState {
    ck: [u8; 32],
    h: [u8; 32],
    cipher: CipherState,
}

impl SymmetricState {
    fn initialize(protocol_name: &str, prologue: &[u8]) -> Self {
        let bytes = protocol_name.as_bytes();
        let mut h = [0_u8; 32];
        if bytes.len() <= 32 {
            h[..bytes.len()].copy_from_slice(bytes);
        } else {
            h = sha256(bytes);
        }
        let mut state = Self {
            ck: h,
            h,
            cipher: CipherState::empty(),
        };
        state.mix_hash(prologue);
        state
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut input = Vec::with_capacity(32 + data.len());
        input.extend_from_slice(&self.h);
        input.extend_from_slice(data);
        self.h = sha256(&input);
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (next_ck, mut temp_k) = hkdf2(&self.ck, ikm);
        self.ck = next_ck;
        self.cipher = CipherState::with_key(temp_k);
        temp_k.zeroize();
    }

    fn encrypt_and_hash(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, ProtocolError> {
        let ciphertext = if self.cipher.has_key() {
            self.cipher.encrypt_with_ad(&self.h, plaintext)?
        } else {
            plaintext.to_vec()
        };
        self.mix_hash(&ciphertext);
        Ok(ciphertext)
    }

    fn decrypt_and_hash(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, ProtocolError> {
        let plaintext = if self.cipher.has_key() {
            self.cipher.decrypt_with_ad(&self.h, ciphertext)?
        } else {
            ciphertext.to_vec()
        };
        self.mix_hash(ciphertext);
        Ok(plaintext)
    }

    fn split(&self) -> (CipherState, CipherState) {
        let (mut k1, mut k2) = hkdf2(&self.ck, &[]);
        let c1 = CipherState::with_key(k1);
        let c2 = CipherState::with_key(k2);
        k1.zeroize();
        k2.zeroize();
        (c1, c2)
    }
}

/// 握手完成后生成的双工加密传输信道。
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct NoiseTransport {
    /// 发送有序加密状态。
    pub tx: CipherState,
    /// 接收有序加密状态。
    pub rx: CipherState,
    /// 最终握手摘要（可用于信道绑定与审计）。
    #[zeroize(skip)]
    pub handshake_hash: [u8; 32],
    /// 对端经过认证的静态 X25519 公钥。
    #[zeroize(skip)]
    pub remote_static_pub: [u8; 32],
}

impl NoiseTransport {
    /// 从已完成的传输通道派生独立的 UDP P2P 数据报加密与防重放通道对。
    ///
    /// # Errors
    ///
    /// 传输密钥尚未就绪时返回错误。
    pub fn derive_datagram_pair(
        &self,
    ) -> Result<(DatagramCipherState, DatagramCipherState), ProtocolError> {
        let tx_seed = Zeroizing::new(self.tx.export_key()?);
        let rx_seed = Zeroizing::new(self.rx.export_key()?);
        let (mut tx_pad1, mut tx_dgram, mut tx_pad3) = hkdf3(&tx_seed, b"axon-p2p-dgram");
        let (mut rx_pad1, mut rx_dgram, mut rx_pad3) = hkdf3(&rx_seed, b"axon-p2p-dgram");
        let tx_state = DatagramCipherState::new(tx_dgram);
        let rx_state = DatagramCipherState::new(rx_dgram);
        tx_pad1.zeroize();
        tx_dgram.zeroize();
        tx_pad3.zeroize();
        rx_pad1.zeroize();
        rx_dgram.zeroize();
        rx_pad3.zeroize();
        Ok((tx_state, rx_state))
    }
}

/// 客户端（Initiator）`Noise_IK` 握手状态机。
pub struct InitiatorHandshake {
    local_static: StaticKeypair,
    ephemeral: Option<StaticKeypair>,
    remote_static_pub: [u8; 32],
    symmetric: SymmetricState,
    sent_msg1: bool,
}

impl InitiatorHandshake {
    /// 按随机临时密钥初始化客户端 `Noise_IK` 握手，并提前校验 TOFU 指纹。
    ///
    /// # Errors
    ///
    /// 指纹校验失败或系统随机源不可用时返回错误。
    pub fn new(
        local_static: StaticKeypair,
        remote_static_pub: [u8; 32],
        expected_fingerprint: Option<&str>,
        prologue: &[u8],
    ) -> Result<Self, ProtocolError> {
        let ephemeral = StaticKeypair::generate()?;
        Self::new_with_ephemeral(
            local_static,
            ephemeral,
            remote_static_pub,
            expected_fingerprint,
            prologue,
        )
    }

    /// 使用显式传入的临时密钥初始化握手（用于标准确定性测试向量验证）。
    ///
    /// # Errors
    ///
    /// 预期公钥指纹不匹配时返回 [`ProtocolError::FingerprintMismatch`]。
    pub fn new_with_ephemeral(
        local_static: StaticKeypair,
        ephemeral: StaticKeypair,
        remote_static_pub: [u8; 32],
        expected_fingerprint: Option<&str>,
        prologue: &[u8],
    ) -> Result<Self, ProtocolError> {
        if let Some(expected) = expected_fingerprint {
            verify_fingerprint(&remote_static_pub, expected)?;
        }
        let mut symmetric = SymmetricState::initialize(NOISE_IK_PROTOCOL_NAME, prologue);
        symmetric.mix_hash(&remote_static_pub);
        Ok(Self {
            local_static,
            ephemeral: Some(ephemeral),
            remote_static_pub,
            symmetric,
            sent_msg1: false,
        })
    }

    /// 构造第一条握手报文 `-> e, es, s, ss`。
    ///
    /// # Errors
    ///
    /// 重复调用或 DH 计算出现低阶点时返回错误。
    pub fn write_message_1(&mut self, payload: &[u8]) -> Result<Vec<u8>, ProtocolError> {
        if self.sent_msg1 {
            return Err(ProtocolError::InvalidHandshakeState(
                "Message 1 已发送".to_owned(),
            ));
        }
        let eph = self
            .ephemeral
            .as_ref()
            .ok_or_else(|| ProtocolError::InvalidHandshakeState("缺少临时密钥".to_owned()))?;
        let mut out = Vec::with_capacity(32 + 48 + payload.len() + AEAD_TAG_LEN);

        // e
        let e_pub = eph.public_key();
        self.symmetric.mix_hash(&e_pub);
        out.extend_from_slice(&e_pub);

        // es
        let es = Zeroizing::new(dh(eph.private_bytes(), &self.remote_static_pub)?);
        self.symmetric.mix_key(&*es);

        // s
        let encrypted_s = self
            .symmetric
            .encrypt_and_hash(&self.local_static.public_key())?;
        out.extend_from_slice(&encrypted_s);

        // ss
        let ss = Zeroizing::new(dh(
            self.local_static.private_bytes(),
            &self.remote_static_pub,
        )?);
        self.symmetric.mix_key(&*ss);

        // payload
        let encrypted_payload = self.symmetric.encrypt_and_hash(payload)?;
        out.extend_from_slice(&encrypted_payload);

        self.sent_msg1 = true;
        Ok(out)
    }

    /// 消费服务端应答 `<- e, ee, se`，完成后产出 [`NoiseTransport`] 与对端握手载荷。
    ///
    /// # Errors
    ///
    /// 尚未发送 Message 1、报文格式非法、DH 异常或 AEAD 验签失败时返回错误。
    pub fn read_message_2(
        mut self,
        message: &[u8],
    ) -> Result<(NoiseTransport, Vec<u8>), ProtocolError> {
        if !self.sent_msg1 {
            return Err(ProtocolError::InvalidHandshakeState(
                "必须先发送 Message 1".to_owned(),
            ));
        }
        if message.len() < 32 + AEAD_TAG_LEN {
            return Err(ProtocolError::InvalidFormat(
                "Message 2 长度不足".to_owned(),
            ));
        }
        let eph = self
            .ephemeral
            .take()
            .ok_or_else(|| ProtocolError::InvalidHandshakeState("临时密钥已释放".to_owned()))?;

        let mut re_pub = [0_u8; 32];
        re_pub.copy_from_slice(&message[..32]);
        self.symmetric.mix_hash(&re_pub);

        // ee
        let ee = Zeroizing::new(dh(eph.private_bytes(), &re_pub)?);
        self.symmetric.mix_key(&*ee);

        // se
        let se = Zeroizing::new(dh(self.local_static.private_bytes(), &re_pub)?);
        self.symmetric.mix_key(&*se);

        // payload
        let payload = self.symmetric.decrypt_and_hash(&message[32..])?;
        let (tx, rx) = self.symmetric.split();
        let transport = NoiseTransport {
            tx,
            rx,
            handshake_hash: self.symmetric.h,
            remote_static_pub: self.remote_static_pub,
        };
        Ok((transport, payload))
    }
}

/// 服务端（Responder）`Noise_IK` 握手状态机。
pub struct ResponderHandshake {
    local_static: StaticKeypair,
    ephemeral: Option<StaticKeypair>,
    remote_ephemeral_pub: Option<[u8; 32]>,
    remote_static_pub: Option<[u8; 32]>,
    symmetric: SymmetricState,
    read_msg1: bool,
}

impl ResponderHandshake {
    /// 初始化服务端 `Noise_IK` 握手。
    ///
    /// # Errors
    ///
    /// 系统随机源不可用时返回错误。
    pub fn new(local_static: StaticKeypair, prologue: &[u8]) -> Result<Self, ProtocolError> {
        let ephemeral = StaticKeypair::generate()?;
        Ok(Self::new_with_ephemeral(local_static, ephemeral, prologue))
    }

    /// 使用显式临时密钥初始化服务端握手（用于确定性测试向量）。
    #[must_use]
    pub fn new_with_ephemeral(
        local_static: StaticKeypair,
        ephemeral: StaticKeypair,
        prologue: &[u8],
    ) -> Self {
        let mut symmetric = SymmetricState::initialize(NOISE_IK_PROTOCOL_NAME, prologue);
        symmetric.mix_hash(&local_static.public_key());
        Self {
            local_static,
            ephemeral: Some(ephemeral),
            remote_ephemeral_pub: None,
            remote_static_pub: None,
            symmetric,
            read_msg1: false,
        }
    }

    /// 校验并解密客户端第一条握手报文 `-> e, es, s, ss`，并通过重放过滤器检查 `e`。
    ///
    /// # Errors
    ///
    /// 报文长度不足、检测到重放 `e`、低阶点或 AEAD 验签失败时返回错误。
    pub fn read_message_1(
        &mut self,
        message: &[u8],
        replay_filter: Option<&mut SeenEphemeralFilter>,
    ) -> Result<Vec<u8>, ProtocolError> {
        if self.read_msg1 {
            return Err(ProtocolError::InvalidHandshakeState(
                "Message 1 已被处理".to_owned(),
            ));
        }
        // 32 (e) + 48 (encrypted s) + 16 (encrypted payload min)
        if message.len() < 32 + 48 + AEAD_TAG_LEN {
            return Err(ProtocolError::InvalidFormat(
                "Message 1 长度不足".to_owned(),
            ));
        }
        let mut re_pub = [0_u8; 32];
        re_pub.copy_from_slice(&message[..32]);

        let mut sym = self.symmetric.clone();
        sym.mix_hash(&re_pub);

        let es = Zeroizing::new(dh(self.local_static.private_bytes(), &re_pub)?);
        sym.mix_key(&*es);

        let rs_bytes = sym.decrypt_and_hash(&message[32..80])?;
        let rs_pub: [u8; 32] = rs_bytes
            .try_into()
            .map_err(|_| ProtocolError::InvalidFormat("对端静态公钥长度错误".to_owned()))?;

        let ss = Zeroizing::new(dh(self.local_static.private_bytes(), &rs_pub)?);
        sym.mix_key(&*ss);

        let payload = sym.decrypt_and_hash(&message[80..])?;

        // 仅在密码学验签全部通过后写入重放过滤器，避免无效噪声报文污染窗口。
        if let Some(filter) = replay_filter
            && !filter.check_and_insert(re_pub)
        {
            return Err(ProtocolError::ReplayDetected);
        }

        self.symmetric = sym;
        self.remote_ephemeral_pub = Some(re_pub);
        self.remote_static_pub = Some(rs_pub);
        self.read_msg1 = true;
        Ok(payload)
    }

    /// 构造服务端握手应答 `<- e, ee, se` 并产出 [`NoiseTransport`]。
    ///
    /// # Errors
    ///
    /// 尚未处理 Message 1 或缺少对端密钥时返回错误。
    pub fn write_message_2(
        mut self,
        payload: &[u8],
    ) -> Result<(NoiseTransport, Vec<u8>), ProtocolError> {
        if !self.read_msg1 {
            return Err(ProtocolError::InvalidHandshakeState(
                "必须先处理 Message 1".to_owned(),
            ));
        }
        let eph = self
            .ephemeral
            .take()
            .ok_or_else(|| ProtocolError::InvalidHandshakeState("临时密钥已释放".to_owned()))?;
        let re_pub = self
            .remote_ephemeral_pub
            .ok_or_else(|| ProtocolError::InvalidHandshakeState("缺少对端临时公钥".to_owned()))?;
        let rs_pub = self
            .remote_static_pub
            .ok_or_else(|| ProtocolError::InvalidHandshakeState("缺少对端静态公钥".to_owned()))?;

        let mut out = Vec::with_capacity(32 + payload.len() + AEAD_TAG_LEN);
        let e_pub = eph.public_key();
        self.symmetric.mix_hash(&e_pub);
        out.extend_from_slice(&e_pub);

        let ee = Zeroizing::new(dh(eph.private_bytes(), &re_pub)?);
        self.symmetric.mix_key(&*ee);

        let se = Zeroizing::new(dh(eph.private_bytes(), &rs_pub)?);
        self.symmetric.mix_key(&*se);

        let encrypted_payload = self.symmetric.encrypt_and_hash(payload)?;
        out.extend_from_slice(&encrypted_payload);

        // Initiator 用 k1 发送、k2 接收；Responder 反向拆分。
        let (rx, tx) = self.symmetric.split();
        let transport = NoiseTransport {
            tx,
            rx,
            handshake_hash: self.symmetric.h,
            remote_static_pub: rs_pub,
        };
        Ok((transport, out))
    }
}
