// Buyer-authorized recovery with a single-use nonce (issue #384).

extern crate std;

use crate::*;
use soroban_sdk::{
    testutils::{
        storage::Persistent as _, Address as _, Events as _, Ledger as _, MockAuth, MockAuthInvoke,
    },
    token, Address, BytesN, Env, Event, IntoVal,
};

const CAP: i128 = 100;
const FUNDS: i128 = 1_000;
const EXPIRY: u32 = 50;

struct Harness {
    env: Env,
    contract: Address,
    client: UptoSessionContractClient<'static>,
    buyer: Address,
    other_buyer: Address,
    seller: Address,
    asset: Address,
}

impl Harness {
    fn new() -> Self {
        let env = Env::default();
        env.mock_all_auths_allowing_non_root_auth();
        let contract = env.register(UptoSessionContract, ());
        let client = UptoSessionContractClient::new(&env, &contract);
        let buyer = Address::generate(&env);
        let other_buyer = Address::generate(&env);
        let seller = Address::generate(&env);
        let asset = env
            .register_stellar_asset_contract_v2(Address::generate(&env))
            .address();
        for account in [&buyer, &other_buyer] {
            token::StellarAssetClient::new(&env, &asset).mint(account, &FUNDS);
        }
        client.initialize(
            &Address::generate(&env),
            &soroban_sdk::vec![
                &env,
                AssetPolicy {
                    asset: asset.clone(),
                    max_session_amount: 10_000,
                    min_session_amount: 1,
                    max_asset_exposure: 10_000,
                    max_buyer_exposure: 10_000,
                }
            ],
        );
        Self {
            env,
            contract,
            client,
            buyer,
            other_buyer,
            seller,
            asset,
        }
    }

    fn open_for(&self, buyer: &Address, key: u8) -> BytesN<32> {
        self.client.create_session(
            buyer,
            &self.seller,
            &self.asset,
            &CAP,
            &EXPIRY,
            &BytesN::from_array(&self.env, &[200; 32]),
            &BytesN::from_array(&self.env, &[key; 32]),
        )
    }

    fn open(&self, key: u8) -> BytesN<32> {
        self.open_for(&self.buyer, key)
    }

    fn at(&self, ledger: u32) {
        self.env.ledger().set_sequence_number(ledger);
    }

    fn balance(&self, of: &Address) -> i128 {
        token::Client::new(&self.env, &self.asset).balance(of)
    }

    fn set_nonce(&self, nonce: u64) {
        self.env.as_contract(&self.contract, || {
            storage::write_recovery_nonce(&self.env, &self.buyer, nonce)
        });
    }

    /// The call must fail with `error`, emit nothing, and leave the nonce, the session,
    /// the liability and the balances untouched.
    fn assert_rejected(&self, id: &BytesN<32>, nonce: u64, error: ContractError) {
        let state = || {
            (
                self.client.get_recovery_nonce(&self.buyer),
                self.client.try_get_session(id),
                self.client.get_escrow_liability(&self.asset),
                self.client.get_buyer_open_sessions(&self.buyer),
                self.balance(&self.buyer),
                self.balance(&self.contract),
            )
        };
        let before = state();
        assert_eq!(
            self.client.try_recover_expired_with_nonce(id, &nonce),
            Err(Ok(error))
        );
        assert!(self
            .env
            .events()
            .all()
            .filter_by_contract(&self.contract)
            .events()
            .is_empty());
        assert_eq!(state(), before);
    }
}

#[test]
fn authorized_recovery_refunds_the_buyer_and_spends_one_nonce() {
    let h = Harness::new();
    let id = h.open(1);
    h.at(EXPIRY);
    assert_eq!(h.client.get_recovery_nonce(&h.buyer), 0);

    assert_eq!(h.client.recover_expired_with_nonce(&id, &0), 1);
    assert_eq!(
        h.env.events().all().filter_by_contract(&h.contract),
        std::vec![
            events::SessionRecovered {
                session_id: id.clone(),
                buyer: h.buyer.clone(),
                asset: h.asset.clone(),
                event_version: 2,
                refunded_amount: CAP,
                expired_at_ledger: EXPIRY,
                recovered_at_ledger: EXPIRY,
            }
            .to_xdr(&h.env, &h.contract),
            events::SessionRecoveryAuthorized {
                session_id: id.clone(),
                buyer: h.buyer.clone(),
                nonce: 0,
                event_version: 1,
            }
            .to_xdr(&h.env, &h.contract),
        ]
    );

    assert_eq!(h.client.get_recovery_nonce(&h.buyer), 1);
    assert_eq!(h.client.get_session(&id).status, SessionStatus::Expired);
    assert_eq!(h.client.get_escrow_liability(&h.asset), 0);
    assert_eq!((h.balance(&h.buyer), h.balance(&h.contract)), (FUNDS, 0));
}

#[test]
fn replayed_stale_and_future_nonces_are_rejected_without_state_change() {
    let h = Harness::new();
    let first = h.open(1);
    let second = h.open(2);
    h.at(EXPIRY);

    // A nonce cannot be used early.
    h.assert_rejected(&first, 1, ContractError::InvalidRecoveryNonce);
    h.assert_rejected(&first, u64::MAX, ContractError::InvalidRecoveryNonce);

    h.client.recover_expired_with_nonce(&first, &0);
    // The same call again, then the spent nonce against another open session.
    h.assert_rejected(&first, 0, ContractError::SessionExpired);
    h.assert_rejected(&first, 1, ContractError::SessionExpired);
    h.assert_rejected(&second, 0, ContractError::InvalidRecoveryNonce);

    assert_eq!(h.client.recover_expired_with_nonce(&second, &1), 2);
    assert_eq!(h.balance(&h.buyer), FUNDS);
}

#[test]
fn ineligible_sessions_do_not_spend_a_nonce() {
    let h = Harness::new();
    let settled = h.open(1);
    let cancelled = h.open(2);
    let rejected = h.open(3);
    let open = h.open(4);
    h.client
        .settle(&settled, &40, &BytesN::from_array(&h.env, &[201; 32]));
    h.client.cancel(&cancelled);
    h.client.reject(&rejected);

    h.at(EXPIRY - 1);
    h.assert_rejected(&open, 0, ContractError::SessionNotExpired);
    h.at(EXPIRY);
    h.assert_rejected(&settled, 0, ContractError::SessionAlreadySettled);
    h.assert_rejected(&cancelled, 0, ContractError::SessionCancelled);
    h.assert_rejected(&rejected, 0, ContractError::SessionRejected);
    // An ID from another network or deployment is unknown here.
    h.assert_rejected(
        &BytesN::from_array(&h.env, &[99; 32]),
        0,
        ContractError::SessionNotFound,
    );

    assert_eq!(h.client.recover_expired_with_nonce(&open, &0), 1);
}

#[test]
fn failed_token_recovery_rolls_the_nonce_back() {
    let h = Harness::new();
    let id = h.open(1);
    let token = token::Client::new(&h.env, &h.asset);
    token.transfer(&h.contract, &h.seller, &1);
    h.at(EXPIRY);
    h.assert_rejected(&id, 0, ContractError::EscrowUnderfunded);

    token.transfer(&h.seller, &h.contract, &1);
    assert_eq!(h.client.recover_expired_with_nonce(&id, &0), 1);
}

#[test]
fn authorization_is_bound_to_the_buyer_the_session_and_the_nonce() {
    let h = Harness::new();
    let id = h.open(1);
    let sibling = h.open(2);
    h.at(EXPIRY);

    let attempt = |signer: &Address, contract: &Address, signed: (&BytesN<32>, u64)| {
        h.client
            .mock_auths(&[MockAuth {
                address: signer,
                invoke: &MockAuthInvoke {
                    contract,
                    fn_name: "recover_expired_with_nonce",
                    args: (signed.0.clone(), signed.1).into_val(&h.env),
                    sub_invokes: &[],
                },
            }])
            .try_recover_expired_with_nonce(&id, &0)
    };
    let other_deployment = h.env.register(UptoSessionContract, ());
    assert!(attempt(&h.seller, &h.contract, (&id, 0)).is_err());
    assert!(attempt(&h.other_buyer, &h.contract, (&id, 0)).is_err());
    assert!(attempt(&h.buyer, &h.contract, (&sibling, 0)).is_err());
    assert!(attempt(&h.buyer, &h.contract, (&id, 1)).is_err());
    assert!(attempt(&h.buyer, &other_deployment, (&id, 0)).is_err());
    assert_eq!(h.client.get_recovery_nonce(&h.buyer), 0);
    assert_eq!(h.client.get_session(&id).status, SessionStatus::Open);

    assert_eq!(attempt(&h.buyer, &h.contract, (&id, 0)), Ok(Ok(1)));
}

#[test]
fn nonces_are_isolated_per_buyer() {
    let h = Harness::new();
    let mine = h.open(1);
    let theirs = h.open_for(&h.other_buyer, 1);
    h.at(EXPIRY);
    h.client.recover_expired_with_nonce(&mine, &0);
    assert_eq!(h.client.get_recovery_nonce(&h.other_buyer), 0);
    assert_eq!(h.client.recover_expired_with_nonce(&theirs, &0), 1);
}

#[test]
fn permissionless_recovery_still_works_and_spends_no_nonce() {
    let h = Harness::new();
    let single = h.open(1);
    let batched = h.open(2);
    h.at(EXPIRY);
    h.env.set_auths(&[]);
    h.client.recover_expired(&single);
    h.client
        .recover_expired_batch(&soroban_sdk::vec![&h.env, batched.clone()]);
    assert_eq!(h.client.get_recovery_nonce(&h.buyer), 0);
    assert_eq!(h.balance(&h.buyer), FUNDS);

    // A buyer authorization that lost that race cannot refund twice.
    h.env.mock_all_auths_allowing_non_root_auth();
    h.assert_rejected(&single, 0, ContractError::SessionExpired);
}

#[test]
fn exhausted_nonce_fails_closed_but_never_traps_the_refund() {
    let h = Harness::new();
    let last = h.open(1);
    let stuck = h.open(2);
    h.at(EXPIRY);
    h.set_nonce(u64::MAX - 1);
    assert_eq!(
        h.client.recover_expired_with_nonce(&last, &(u64::MAX - 1)),
        u64::MAX
    );
    h.assert_rejected(&stuck, u64::MAX, ContractError::SequenceExhausted);

    h.client.recover_expired(&stuck);
    assert_eq!(h.balance(&h.buyer), FUNDS);
}

#[test]
fn spending_a_nonce_extends_its_storage_ttl() {
    let h = Harness::new();
    let id = h.open(1);
    h.at(EXPIRY);
    h.client.recover_expired_with_nonce(&id, &0);
    let ttl = h.env.as_contract(&h.contract, || {
        h.env
            .storage()
            .persistent()
            .get_ttl(&storage::DataKey::RecoveryNonce(h.buyer.clone()))
    });
    assert_eq!(ttl, storage::TTL_EXTENSION_AMOUNT);
}
