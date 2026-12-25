//! A real Scruple mint on this computer, with a made-up chain behind it, so
//! tests can pay without real money. After the SDK's own test setup.

use std::net::SocketAddr;
use std::sync::Arc;

use parking_lot::Mutex;
use scruple_cash_core::{
    CustodyMode, GuardianDescriptor, Network, derive_multisig_pubkey, parse_bech32m_for_network,
};
use scruple_mint_api::{ApiConfig, ApiState, RateLimitConfig, build_router, serve_listener};
use scruple_mint_fed::{
    COLD_VAULT_ACCOUNT, FedStorage, FederationConfig, FederationEngine, GuardianBftKeypair,
    GuardianQuorum, HOT_POOL_ACCOUNT, MockScrupleL1Rpc, Output, ScrupleCashZkVerifier,
    VaultKeyManager, VaultTier,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::wallet::{Options, Wallets};
use super::{Record, records::RecordStatus};

/// What goes wrong with the next request to a path.
#[derive(Clone, Copy, PartialEq)]
pub enum Fault {
    /// The mint does its work, but the answer is lost.
    LoseAnswer,
    /// The request never arrives.
    LoseRequest,
}

pub struct TestMint {
    pub url: String,
    engine: Arc<FederationEngine<MockScrupleL1Rpc, ScrupleCashZkVerifier>>,
    chain: MockScrupleL1Rpc,
    fault: Arc<Mutex<Option<(&'static str, Fault)>>>,
    stop: watch::Sender<bool>,
}

impl Drop for TestMint {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

impl TestMint {
    /// `seed` tells two mints in one test apart.
    pub async fn start(seed: u8) -> Self {
        let cold = [seed.wrapping_add(0x10); 64];
        let hot = [seed.wrapping_add(0x20); 64];
        let guardian = GuardianBftKeypair::from_seed(0, &[seed; 32]);
        let net = Network::Devnet;

        let behind = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let front = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let url = format!("http://{}", front.local_addr().unwrap());

        let mut config = FederationConfig::default_for_network(
            net,
            1,
            vec![GuardianDescriptor {
                guardian_id: 0,
                name: "test".into(),
                url: url.clone(),
                mldsa65_pk: guardian.public_key.to_vec(),
                cold_master_pk: derive_multisig_pubkey(&cold, COLD_VAULT_ACCOUNT, 0),
                hot_master_pk: derive_multisig_pubkey(&hot, HOT_POOL_ACCOUNT, 0),
            }],
            1_800_000_000,
        );
        config.custody_mode = CustodyMode::SingleNodeDev;
        config.fees.swap_fee_grains = 1;
        config.fees.min_melt_fee_reserve_grains = 5_000;

        let quorum = GuardianQuorum::new(1, &config.guardians, vec![guardian]).unwrap();
        let mut keys =
            VaultKeyManager::from_seeds_for_setup(net, 1, &[cold], vec![hot], 8).unwrap();
        let chain = MockScrupleL1Rpc::new(net);
        let pool = keys.derive_address(VaultTier::HotPayoutPool, 0).unwrap();
        chain.credit_confirmed_outputs(vec![Output::new_v2(pool.addr_hash, 5_000_000)]);
        chain.mine_empty_blocks(3);
        let storage = FedStorage::in_memory().unwrap();
        let engine = FederationEngine::new(
            config,
            quorum,
            keys,
            storage,
            chain.clone(),
            ScrupleCashZkVerifier,
        );
        let engine = Arc::new(engine.unwrap());
        engine.tick_l1_sync().unwrap();

        let (stop, stopped) = watch::channel(false);
        let state = ApiState::new(
            Arc::clone(&engine),
            ApiConfig {
                rate_limit: RateLimitConfig::permissive(),
                ..ApiConfig::default()
            },
        );
        let upstream = behind.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = serve_listener(behind, build_router(state), stopped).await;
        });
        let fault = Arc::new(Mutex::new(None));
        let (faults, mut stopped) = (Arc::clone(&fault), stop.subscribe());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stopped.changed() => return,
                    client = front.accept() => {
                        let Ok((client, _)) = client else { return };
                        let faults = Arc::clone(&faults);
                        tokio::spawn(async move { forward(client, upstream, faults).await });
                    }
                }
            }
        });
        Self {
            url,
            engine,
            chain,
            fault,
            stop,
        }
    }

    pub fn options(&self) -> Options {
        Options {
            network: Network::Devnet,
            default_mint: self.url.clone(),
            local_mints: true,
        }
    }

    /// The next request to `path` goes wrong, once.
    pub fn fail_next(&self, path: &'static str, fault: Fault) {
        *self.fault.lock() = Some((path, fault));
    }

    pub fn has_failed(&self) -> bool {
        self.fault.lock().is_none()
    }

    /// Someone pays `grains` to `address`, and the network confirms it.
    pub fn pay(&self, address: &str, grains: u64) {
        let (_, hash) = parse_bech32m_for_network(address, Network::Devnet).unwrap();
        self.chain
            .credit_confirmed_outputs(vec![Output::new_v2(hash, grains)]);
        self.chain.mine_empty_blocks(3);
        self.engine.tick_l1_sync().unwrap();
    }

    /// Sends out waiting withdrawals and confirms them.
    pub fn pay_out(&self) {
        self.engine.tick_melt_batch().unwrap();
        self.chain.mine_mempool_block();
        self.chain.mine_empty_blocks(2);
        self.engine.tick_l1_sync().unwrap();
    }

    /// Puts `grains` in a wallet the way a user would.
    pub async fn fund(&self, wallet: &Wallets, grains: u64) -> Record {
        let mint = wallet.state().mints[0].id.clone();
        let asked = wallet.request_deposit(grains, &mint).await.unwrap();
        assert_eq!(asked.status, RecordStatus::Pending);
        self.pay(asked.address.as_deref().unwrap(), grains);
        wallet.refresh().await.unwrap();
        wallet.state().record(&asked.id).unwrap().clone()
    }
}

async fn forward(
    mut client: TcpStream,
    upstream: SocketAddr,
    faults: Arc<Mutex<Option<(&'static str, Fault)>>>,
) -> Option<()> {
    let (head, body) = read_message(&mut client).await?;
    let path = head.split_whitespace().nth(1)?.to_string();
    let fault = {
        let mut next = faults.lock();
        match *next {
            Some((at, fault)) if at == path => {
                *next = None;
                Some(fault)
            }
            _ => None,
        }
    };
    if fault == Some(Fault::LoseRequest) {
        return None;
    }
    let mut server = TcpStream::connect(upstream).await.ok()?;
    // One request a connection, so every one of them passes the check above.
    let head: String = head
        .split("\r\n")
        .filter(|l| !l.is_empty() && !l.to_ascii_lowercase().starts_with("connection:"))
        .map(|l| format!("{l}\r\n"))
        .collect();
    let head = format!("{head}connection: close\r\n\r\n");
    server.write_all(head.as_bytes()).await.ok()?;
    server.write_all(&body).await.ok()?;
    let mut answer = Vec::new();
    server.read_to_end(&mut answer).await.ok()?;
    if fault.is_none() {
        client.write_all(&answer).await.ok()?;
    }
    Some(())
}

async fn read_message(from: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let end = loop {
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        if from.read_buf(&mut buf).await.ok()? == 0 {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    let length: usize = head
        .to_ascii_lowercase()
        .split("\r\n")
        .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
        .unwrap_or(0);
    let mut body = buf.split_off(end);
    while body.len() < length {
        if from.read_buf(&mut body).await.ok()? == 0 {
            return None;
        }
    }
    Some((head, body))
}
