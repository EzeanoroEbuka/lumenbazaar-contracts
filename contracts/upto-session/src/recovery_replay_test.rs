// Recovery replay protection (issue #386).
//
// Recovery is permissionless and always pays the stored buyer, so the property
// that keeps it safe is single use: each expired session can be refunded once,
// through either entry point, at any later ledger. Every rejected attempt below
// is checked against a full snapshot of balances, aggregates, and the session
// record, and must emit no event. The one exemption is a mixed batch, whose
// single event must belong to the one session that was really recovered.

extern crate std;

use crate::*;
use soroban_sdk::{
    testutils::{Address as _, Events as _, Ledger as _},
    token, Address, BytesN, Env, Event, Vec,
};
use std::vec::Vec as StdVec;

const CAP: i128 = 100;
const FUNDS: i128 = 1_000;
const EXPIRY: u32 = 50;
/// Regression ceiling for one full batch, about twice the native cost measured
/// when this test was added (9.9 million).
const MAX_BATCH_INSTRUCTIONS: i64 = 20_000_000;

struct Harness {
    env: Env,
    contract: Address,
    client: UptoSessionContractClient<'static>,
    buyer: Address,
    seller: Address,
    asset: Address,
}

/// Everything a replay could corrupt.
#[derive(Debug, PartialEq)]
struct Snapshot {
    buyer: i128,
    seller: i128,
    escrow: i128,
    liability: i128,
    buyer_exposure: i128,
    seller_exposure: i128,
    buyer_open: u32,
    seller_open: u32,
    counts: SessionStateCounts,
    sessions: StdVec<Session>,
}

impl Harness {
    fn new() -> Self {
        let env = Env::default();
        env.mock_all_auths_allowing_non_root_auth();
        let contract = env.register(UptoSessionContract, ());
        let client = UptoSessionContractClient::new(&env, &contract);
        let admin = Address::generate(&env);
        let buyer = Address::generate(&env);
        let seller = Address::generate(&env);
        let asset = env
            .register_stellar_asset_contract_v2(Address::generate(&env))
            .address();
        token::StellarAssetClient::new(&env, &asset).mint(&buyer, &FUNDS);
        client.initialize(
            &admin,
            &soroban_sdk::vec![
                &env,
                AssetPolicy {
                    asset: asset.clone(),
                    max_session_amount: i128::MAX,
                    min_session_amount: 1,
                    max_asset_exposure: i128::MAX,
                    max_buyer_exposure: i128::MAX,
                }
            ],
        );
        Self {
            env,
            contract,
            client,
            buyer,
            seller,
            asset,
        }
    }

    fn key(&self, byte: u8) -> BytesN<32> {
        BytesN::from_array(&self.env, &[byte; 32])
    }

    /// Identical terms every time; only the idempotency key differs.
    fn open(&self, key: u8) -> BytesN<32> {
        self.client.create_session(
            &self.buyer,
            &self.seller,
            &self.asset,
            &CAP,
            &EXPIRY,
            &self.key(200),
            &self.key(key),
        )
    }

    fn at(&self, ledger: u32) {
        self.env.ledger().set_sequence_number(ledger);
    }

    fn batch(&self, ids: &[&BytesN<32>]) -> Vec<BytesN<32>> {
        let mut batch = Vec::new(&self.env);
        for id in ids {
            batch.push_back((*id).clone());
        }
        batch
    }

    /// Contract events emitted by the most recent invocation only.
    fn event_count(&self) -> usize {
        self.env
            .events()
            .all()
            .filter_by_contract(&self.contract)
            .events()
            .len()
    }

    fn snapshot(&self, ids: &[&BytesN<32>]) -> Snapshot {
        let balances = token::Client::new(&self.env, &self.asset);
        Snapshot {
            buyer: balances.balance(&self.buyer),
            seller: balances.balance(&self.seller),
            escrow: balances.balance(&self.contract),
            liability: self.client.get_escrow_liability(&self.asset),
            buyer_exposure: self.client.get_buyer_exposure(&self.buyer, &self.asset),
            seller_exposure: self.client.get_seller_exposure(&self.seller, &self.asset),
            buyer_open: self.client.get_buyer_open_sessions(&self.buyer),
            seller_open: self.client.get_seller_open_sessions(&self.seller),
            counts: self.client.get_session_state_counts(),
            sessions: ids.iter().map(|id| self.client.get_session(id)).collect(),
        }
    }

    /// Replays `id` through both entry points and requires both to be inert.
    fn assert_replay_is_inert(
        &self,
        id: &BytesN<32>,
        error: ContractError,
        status: BatchRecoveryStatus,
    ) {
        let before = self.snapshot(&[id]);

        assert_eq!(self.client.try_recover_expired(id), Err(Ok(error)));
        assert_eq!(self.event_count(), 0, "a rejected replay must not emit");

        let results = self.client.recover_expired_batch(&self.batch(&[id]));
        assert_eq!(self.event_count(), 0, "a batch replay must not emit");
        assert_eq!(
            results,
            soroban_sdk::vec![
                &self.env,
                BatchRecoveryResult {
                    session_id: id.clone(),
                    status,
                    refunded_amount: 0,
                }
            ]
        );

        assert_eq!(self.snapshot(&[id]), before);
    }
}

#[test]
fn recovery_replay_is_inert_through_both_entry_points_at_any_later_ledger() {
    for batch_first in [false, true] {
        let h = Harness::new();
        let id = h.open(1);
        // A second open session leaves collateral in escrow, so a broken replay
        // guard would have real funds to pay out a second time.
        let bystander = h.open(2);
        h.at(EXPIRY);

        if batch_first {
            let results = h.client.recover_expired_batch(&h.batch(&[&id]));
            assert_eq!(
                results.get(0).unwrap().status,
                BatchRecoveryStatus::Recovered
            );
        } else {
            h.client.recover_expired(&id);
        }
        assert_eq!(h.event_count(), 1);

        let recovered = h.snapshot(&[&id, &bystander]);
        assert_eq!(recovered.buyer, FUNDS - CAP);
        assert_eq!(recovered.escrow, CAP);
        assert_eq!(recovered.liability, CAP);
        assert_eq!(recovered.buyer_open, 1);
        assert_eq!(recovered.counts.expired, 1);

        for ledger in [EXPIRY, EXPIRY + 1, EXPIRY + 100_000] {
            h.at(ledger);
            h.assert_replay_is_inert(
                &id,
                ContractError::SessionExpired,
                BatchRecoveryStatus::AlreadyRecovered,
            );
        }
        assert_eq!(h.snapshot(&[&id, &bystander]), recovered);
        assert_eq!(
            h.client.get_session(&id).finalized_ledger,
            Some(EXPIRY),
            "a replay must not move the finalization ledger"
        );
    }
}

#[test]
fn premature_recovery_is_inert_and_does_not_block_the_boundary_ledger() {
    let h = Harness::new();
    let id = h.open(1);

    for ledger in [0, EXPIRY - 1] {
        h.at(ledger);
        h.assert_replay_is_inert(
            &id,
            ContractError::SessionNotExpired,
            BatchRecoveryStatus::NotExpired,
        );
    }

    h.at(EXPIRY);
    h.client.recover_expired(&id);
    assert_eq!(h.snapshot(&[&id]).buyer, FUNDS);
}

#[test]
fn recovery_attempts_against_other_terminal_states_are_inert() {
    let h = Harness::new();
    let settled = h.open(1);
    let cancelled = h.open(2);
    let rejected = h.open(3);
    h.open(4);
    h.client.settle(&settled, &40, &h.key(201));
    h.client.cancel(&cancelled);
    h.client.reject(&rejected);

    h.at(EXPIRY);
    for (id, error, status) in [
        (
            &settled,
            ContractError::SessionAlreadySettled,
            BatchRecoveryStatus::AlreadySettled,
        ),
        (
            &cancelled,
            ContractError::SessionCancelled,
            BatchRecoveryStatus::AlreadyCancelled,
        ),
        (
            &rejected,
            ContractError::SessionRejected,
            BatchRecoveryStatus::AlreadyRejected,
        ),
    ] {
        h.assert_replay_is_inert(id, error, status);
    }
}

#[test]
fn mixed_batch_refunds_only_the_unrecovered_session_and_emits_once() {
    let h = Harness::new();
    let replayed = h.open(1);
    let fresh = h.open(2);
    h.at(EXPIRY);
    h.client.recover_expired(&replayed);
    let before = h.client.get_session(&replayed);

    let results = h
        .client
        .recover_expired_batch(&h.batch(&[&replayed, &fresh, &fresh, &replayed]));

    // Read events first: any later call replaces the last invocation's events.
    assert_eq!(
        h.env.events().all().filter_by_contract(&h.contract),
        std::vec![events::SessionRecovered {
            session_id: fresh.clone(),
            buyer: h.buyer.clone(),
            asset: h.asset.clone(),
            event_version: 2,
            refunded_amount: CAP,
            expired_at_ledger: EXPIRY,
            recovered_at_ledger: EXPIRY,
        }
        .to_xdr(&h.env, &h.contract)]
    );
    let outcome: StdVec<_> = results
        .iter()
        .map(|result| (result.status, result.refunded_amount))
        .collect();
    assert_eq!(
        outcome,
        [
            (BatchRecoveryStatus::AlreadyRecovered, 0),
            (BatchRecoveryStatus::Recovered, CAP),
            (BatchRecoveryStatus::Duplicate, 0),
            (BatchRecoveryStatus::Duplicate, 0),
        ]
    );

    assert_eq!(h.client.get_session(&replayed), before);
    let after = h.snapshot(&[&fresh]);
    assert_eq!((after.buyer, after.escrow, after.liability), (FUNDS, 0, 0));
    assert_eq!((after.buyer_open, after.counts.expired), (0, 2));
}

#[test]
fn full_batch_replay_is_bounded_and_inert() {
    let h = Harness::new();
    // The test host charges setup and snapshots to one budget. Lift it here and
    // bound the batch invocation itself below.
    h.env.cost_estimate().budget().reset_unlimited();
    let ids: StdVec<_> = (0..MAX_RECOVERY_BATCH_SIZE as u8)
        .map(|key| h.open(key + 1))
        .collect();
    let refs: StdVec<_> = ids.iter().collect();
    let batch = h.batch(&refs);
    h.at(EXPIRY);

    let results = h.client.recover_expired_batch(&batch);
    let instructions = h.env.cost_estimate().resources().instructions;
    assert!(
        instructions < MAX_BATCH_INSTRUCTIONS,
        "a full batch used {instructions} instructions"
    );
    assert_eq!(h.event_count(), ids.len());
    assert!(results
        .iter()
        .all(|result| result.status == BatchRecoveryStatus::Recovered));
    let recovered = h.snapshot(&refs);
    assert_eq!(recovered.buyer, FUNDS);

    let replay = h.client.recover_expired_batch(&batch);
    assert_eq!(h.event_count(), 0);
    assert!(replay.iter().all(|result| {
        result.status == BatchRecoveryStatus::AlreadyRecovered && result.refunded_amount == 0
    }));
    assert_eq!(h.snapshot(&refs), recovered);
}

#[test]
fn recreating_recovered_terms_yields_a_distinct_independently_recoverable_session() {
    let h = Harness::new();
    let first = h.open(1);
    h.at(EXPIRY);
    h.client.recover_expired(&first);

    // Same buyer, seller, asset, cap, and resource with a new key and a later
    // expiry, the closest legitimate request to a replay of the first session.
    let second = h.client.create_session(
        &h.buyer,
        &h.seller,
        &h.asset,
        &CAP,
        &(EXPIRY * 2),
        &h.key(200),
        &h.key(2),
    );
    assert_ne!(first, second);

    // The old ID cannot reach the new session's escrow.
    h.assert_replay_is_inert(
        &first,
        ContractError::SessionExpired,
        BatchRecoveryStatus::AlreadyRecovered,
    );
    assert_eq!(h.client.get_session(&second).status, SessionStatus::Open);

    h.at(EXPIRY * 2);
    h.client.recover_expired(&second);
    assert_eq!(h.snapshot(&[&second]).buyer, FUNDS);
}

#[test]
fn undercollateralized_recovery_fails_closed_and_can_be_retried_once_funded() {
    let h = Harness::new();
    let id = h.open(1);
    let elsewhere = Address::generate(&h.env);
    let balances = token::Client::new(&h.env, &h.asset);
    balances.transfer(&h.contract, &elsewhere, &1);
    h.at(EXPIRY);

    // A failed attempt is not a consumed attempt: the session stays open.
    h.assert_replay_is_inert(
        &id,
        ContractError::EscrowUnderfunded,
        BatchRecoveryStatus::EscrowUnavailable,
    );
    assert_eq!(h.client.get_session(&id).status, SessionStatus::Open);

    balances.transfer(&elsewhere, &h.contract, &1);
    h.client.recover_expired(&id);
    assert_eq!(h.event_count(), 1);
    h.assert_replay_is_inert(
        &id,
        ContractError::SessionExpired,
        BatchRecoveryStatus::AlreadyRecovered,
    );
    assert_eq!(h.snapshot(&[&id]).buyer, FUNDS);
}

#[test]
fn session_ids_from_another_network_or_deployment_are_not_recoverable() {
    let h = Harness::new();
    let id = h.open(1);
    let derive = |network: [u8; 32], contract: &Address| {
        h.env.ledger().set_network_id(network);
        h.env.as_contract(contract, || {
            ids::derive_session_id(
                &h.env,
                &ids::SessionIdInput {
                    buyer: &h.buyer,
                    seller: &h.seller,
                    asset: &h.asset,
                    max_amount: CAP,
                    expires_at_ledger: EXPIRY,
                    resource_hash: &h.key(200),
                    sequence: 0,
                    idempotency_key: &h.key(1),
                },
            )
        })
    };
    let home = h.env.ledger().network_id().to_array();
    let other_deployment = h.env.register(UptoSessionContract, ());

    // Control: the same derivation reproduces the real ID on this network, so
    // the mismatches below come from the domain and nothing else.
    assert_eq!(derive(home, &h.contract), id);
    let foreign_network = derive([9; 32], &h.contract);
    let foreign_deployment = derive(home, &other_deployment);
    h.env.ledger().set_network_id(home);

    h.at(EXPIRY);
    let before = h.snapshot(&[&id]);
    for foreign in [&foreign_network, &foreign_deployment] {
        assert_ne!(foreign, &id);
        assert_eq!(
            h.client.try_recover_expired(foreign),
            Err(Ok(ContractError::SessionNotFound))
        );
        assert_eq!(h.event_count(), 0);
        let results = h.client.recover_expired_batch(&h.batch(&[foreign]));
        assert_eq!(h.event_count(), 0);
        assert_eq!(
            results.get(0).unwrap().status,
            BatchRecoveryStatus::NotFound
        );
    }
    assert_eq!(h.snapshot(&[&id]), before);
}
