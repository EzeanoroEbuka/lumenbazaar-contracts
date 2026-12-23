// Settlement caller capability query (issue #385).
//
// The query must agree with `settle` for every caller and session state, and it
// must never act as an authorization or change anything.

extern crate std;

use crate::*;
use soroban_sdk::{
    testutils::{Address as _, Events as _, Ledger as _},
    token, Address, BytesN, Env,
};

const CAP: i128 = 500;
const EXPIRY: u32 = 50;

struct Harness {
    env: Env,
    contract: Address,
    client: UptoSessionContractClient<'static>,
    admin: Address,
    buyer: Address,
    seller: Address,
    asset: Address,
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
        token::StellarAssetClient::new(&env, &asset).mint(&buyer, &10_000);
        client.initialize(
            &admin,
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
            admin,
            buyer,
            seller,
            asset,
        }
    }

    fn hash(&self, byte: u8) -> BytesN<32> {
        BytesN::from_array(&self.env, &[byte; 32])
    }

    fn open(&self, key: u8) -> BytesN<32> {
        self.client.create_session(
            &self.buyer,
            &self.seller,
            &self.asset,
            &CAP,
            &EXPIRY,
            &self.hash(200),
            &self.hash(key),
        )
    }

    fn query(&self, id: &BytesN<32>, caller: &Address) -> SettlementCallerCapability {
        self.client.get_settlement_caller_capability(id, caller)
    }

    /// Every party must see the same session-side reason and no capability.
    fn assert_nobody_can_settle(&self, id: &BytesN<32>, reason: SettlementRejectionReason) {
        for caller in [&self.seller, &self.buyer, &self.admin] {
            let capability = self.query(id, caller);
            assert!(!capability.can_settle, "{reason:?}");
            assert_eq!(capability.max_settleable_amount, 0);
            assert_eq!(capability.rejection_reason, reason);
        }
    }
}

#[test]
fn only_the_stored_seller_has_the_capability() {
    let h = Harness::new();
    let id = h.open(1);
    h.env.ledger().set_sequence_number(7);

    let seller = h.query(&id, &h.seller);
    assert_eq!(
        seller,
        SettlementCallerCapability {
            response_version: 1,
            session_id: id.clone(),
            caller: h.seller.clone(),
            caller_role: SettlementCallerRole::Seller,
            can_settle: true,
            rejection_reason: SettlementRejectionReason::None,
            max_settleable_amount: CAP,
            expires_at_ledger: EXPIRY,
            current_ledger: 7,
        }
    );

    for (caller, role) in [
        (&h.buyer, SettlementCallerRole::Buyer),
        (&h.admin, SettlementCallerRole::Unrelated),
        (&h.contract, SettlementCallerRole::Unrelated),
        (&h.asset, SettlementCallerRole::Unrelated),
    ] {
        assert_eq!(
            h.query(&id, caller),
            SettlementCallerCapability {
                caller: caller.clone(),
                caller_role: role,
                can_settle: false,
                max_settleable_amount: 0,
                ..seller.clone()
            }
        );
    }
}

#[test]
fn unknown_sessions_report_no_role() {
    let h = Harness::new();
    let missing = h.hash(99);
    for caller in [&h.seller, &h.buyer] {
        assert_eq!(
            h.query(&missing, caller),
            SettlementCallerCapability {
                response_version: 1,
                session_id: missing.clone(),
                caller: caller.clone(),
                caller_role: SettlementCallerRole::Unknown,
                can_settle: false,
                rejection_reason: SettlementRejectionReason::NotFound,
                max_settleable_amount: 0,
                expires_at_ledger: 0,
                current_ledger: 0,
            }
        );
    }
}

#[test]
fn capability_ends_exactly_at_expiry_and_agrees_with_settle() {
    let h = Harness::new();
    let last_moment = h.open(1);
    let too_late = h.open(2);

    h.env.ledger().set_sequence_number(EXPIRY - 1);
    let capability = h.query(&last_moment, &h.seller);
    assert!(capability.can_settle);
    // The reported maximum is really settleable, and one unit more is not.
    assert_eq!(
        h.client.try_settle(
            &last_moment,
            &(capability.max_settleable_amount + 1),
            &h.hash(3)
        ),
        Err(Ok(ContractError::AmountExceedsCap))
    );
    h.client
        .settle(&last_moment, &capability.max_settleable_amount, &h.hash(3));

    h.env.ledger().set_sequence_number(EXPIRY);
    h.assert_nobody_can_settle(&too_late, SettlementRejectionReason::Expired);
    assert_eq!(
        h.client.try_settle(&too_late, &CAP, &h.hash(3)),
        Err(Ok(ContractError::ExpiredSession))
    );
}

#[test]
fn terminal_sessions_give_nobody_the_capability() {
    let h = Harness::new();
    let settled = h.open(1);
    let cancelled = h.open(2);
    let rejected = h.open(3);
    let recovered = h.open(4);
    h.client.settle(&settled, &1, &h.hash(5));
    h.client.cancel(&cancelled);
    h.client.reject(&rejected);
    h.assert_nobody_can_settle(&settled, SettlementRejectionReason::AlreadySettled);
    h.assert_nobody_can_settle(&cancelled, SettlementRejectionReason::AlreadyCancelled);
    h.assert_nobody_can_settle(&rejected, SettlementRejectionReason::AlreadyRejected);

    h.env.ledger().set_sequence_number(EXPIRY);
    h.client.recover_expired(&recovered);
    h.assert_nobody_can_settle(&recovered, SettlementRejectionReason::AlreadyExpired);
}

#[test]
fn capability_tracks_cap_reductions_and_collateral() {
    let h = Harness::new();
    let id = h.open(1);
    h.client.reduce_session_cap(&id, &200);
    assert_eq!(h.query(&id, &h.seller).max_settleable_amount, 200);

    let token = token::Client::new(&h.env, &h.asset);
    token.transfer(&h.contract, &h.admin, &1);
    h.assert_nobody_can_settle(&id, SettlementRejectionReason::EscrowUnderfunded);
    assert_eq!(
        h.client.try_settle(&id, &200, &h.hash(3)),
        Err(Ok(ContractError::EscrowUnderfunded))
    );

    token.transfer(&h.admin, &h.contract, &1);
    assert!(h.query(&id, &h.seller).can_settle);
}

#[test]
fn query_is_read_only_and_never_replaces_seller_authorization() {
    let h = Harness::new();
    let id = h.open(1);
    let session = h.client.get_session(&id);

    h.env.set_auths(&[]);
    let first = h.query(&id, &h.seller);
    assert!(first.can_settle);
    assert!(h.env.auths().is_empty());
    assert!(h
        .env
        .events()
        .all()
        .filter_by_contract(&h.contract)
        .events()
        .is_empty());
    assert_eq!(h.query(&id, &h.seller), first);

    // A positive answer does not let an unsigned call through.
    assert!(h.client.try_settle(&id, &CAP, &h.hash(3)).is_err());
    assert_eq!(h.client.get_session(&id), session);
    assert_eq!(h.client.get_escrow_liability(&h.asset), CAP);
}
