//! Stage 4 animal market of the local Mock backend (Spec Sections 3.7 and 3.8).
//!
//! Same rules as the vehicle mock (`vehicles.rs`): one savegame secret for all boards, masked
//! `seller_server_id` / `create_action_id` on other savegames' listings, idempotent actions, the
//! cancel answers (`EXPIRED`, repeated cancel, `NOT_CREATED`) and settlements that stay until
//! `ACK_SETTLEMENT`. Online auctions live in [`auctions`]. Lets the mod side test the animal bridge
//! before the backend exists.

mod auctions;

use super::{now_unix_secs, LocalMockBackend, MockState, MOCK_FOREIGN_SERVER_ID};
use crate::api::types::{
    AnimalActionRequest, AnimalActionResultDto, AnimalSettlementDto, AnimalStateResponse,
    AnimalSubAction, AnimalsDto, OnlineAnimalListingDto,
};
use crate::bridge::xml::sanitize_market_name;
use auctions::MockBid;
use std::collections::{BTreeMap, BTreeSet};

/// Open listings per farm (counted apart from the contract board), auctions included.
const MAX_OPEN_LISTINGS_PER_FARM: usize = 20;
/// Action results stay in the state this long, like on the backend.
const RESULT_WINDOW_SECS: i64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListingStatus {
    Open,
    Sold,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone)]
struct MockAnimalListing {
    /// Unmasked: `seller_server_id`, `create_action_id` and the auction's highest bidder are masked
    /// per caller in the snapshot.
    dto: OnlineAnimalListingDto,
    expires_at: i64,
    status: ListingStatus,
    /// Auctions only: the one active bid (every lower bid was refunded when it was outbid).
    high_bid: Option<MockBid>,
}

#[derive(Debug, Clone)]
struct MockAnimalResult {
    created_at: i64,
    dto: AnimalActionResultDto,
}

#[derive(Debug, Clone)]
struct MockAnimalSettlement {
    acked: bool,
    dto: AnimalSettlementDto,
}

/// Animal market part of [`MockState`].
#[derive(Debug)]
pub(super) struct MockAnimalMarket {
    pub(super) supported: bool,
    /// `animal_auctions_supported` (Spec Section 3.8).
    pub(super) auctions_supported: bool,
    listings: Vec<MockAnimalListing>,
    /// Keyed by `(server_id, action_id)`.
    results: BTreeMap<(String, String), MockAnimalResult>,
    settlements: Vec<MockAnimalSettlement>,
    /// `(server_id, create_action_id)` cancelled before the listing was ever created.
    blocked_creates: BTreeSet<(String, String)>,
    next_listing_seq: u64,
    next_settlement_seq: u64,
}

impl Default for MockAnimalMarket {
    fn default() -> Self {
        let now = now_unix_secs();
        let listings = vec![
            foreign_listing(1, holstein_herd(), 1.2, now + 172_800),
            foreign_listing(2, gray_horse(), 1.45, now + 86_400),
            auctions::foreign_auction(3, landrace_pigs(), 0.9, 1.6, now + 43_200),
        ];
        Self {
            supported: true,
            auctions_supported: true,
            listings,
            results: BTreeMap::new(),
            settlements: Vec::new(),
            blocked_creates: BTreeSet::new(),
            next_listing_seq: 4,
            next_settlement_seq: 1,
        }
    }
}

fn holstein_herd() -> AnimalsDto {
    AnimalsDto {
        sub_type: "COW_HOLSTEIN".to_string(),
        animal_type: "COW".to_string(),
        num_animals: 8,
        age: 26,
        health: 100,
        reproduction: 45,
        extra: BTreeMap::new(),
    }
}

fn gray_horse() -> AnimalsDto {
    AnimalsDto {
        sub_type: "HORSE_GRAY".to_string(),
        animal_type: "HORSE".to_string(),
        num_animals: 1,
        age: 38,
        health: 96,
        reproduction: 0,
        extra: BTreeMap::from([
            ("dirt".to_string(), "10".to_string()),
            ("fitness".to_string(), "82".to_string()),
            ("name".to_string(), "Blitz".to_string()),
            ("riding".to_string(), "64".to_string()),
        ]),
    }
}

fn landrace_pigs() -> AnimalsDto {
    AnimalsDto {
        sub_type: "PIG_LANDRACE".to_string(),
        animal_type: "PIG".to_string(),
        num_animals: 20,
        age: 14,
        health: 90,
        reproduction: 0,
        extra: BTreeMap::new(),
    }
}

fn foreign_listing(
    seq: u64,
    animals: AnimalsDto,
    price_factor: f64,
    expires_at: i64,
) -> MockAnimalListing {
    MockAnimalListing {
        dto: OnlineAnimalListingDto {
            remote_id: format!("mock_a_{seq}"),
            create_action_id: format!("{MOCK_FOREIGN_SERVER_ID}_8000_{seq}"),
            sale_mode: "FIXED".to_string(),
            seller_server_id: MOCK_FOREIGN_SERVER_ID.to_string(),
            seller_farm_id: 1,
            seller_name: "Nordhof [Mock EU]".to_string(),
            price_factor,
            remaining_seconds: 0,
            status: "OPEN".to_string(),
            animals,
            auction: None,
        },
        expires_at,
        status: ListingStatus::Open,
        high_bid: None,
    }
}

/// Settlement without the auction-only fields.
fn settlement(
    settlement_id: String,
    settlement_type: &str,
    target: (&str, i32),
    listing: &OnlineAnimalListingDto,
    price_factor: f64,
) -> AnimalSettlementDto {
    AnimalSettlementDto {
        settlement_id,
        settlement_type: settlement_type.to_string(),
        target_server_id: target.0.to_string(),
        target_farm_id: target.1,
        remote_id: listing.remote_id.clone(),
        create_action_id: String::new(),
        buy_action_id: String::new(),
        price_factor,
        buyer_name: String::new(),
        seller_name: String::new(),
        bid_action_id: String::new(),
        reason: String::new(),
        animals: None,
    }
}

impl MockAnimalMarket {
    fn next_settlement_id(&mut self) -> String {
        let seq = self.next_settlement_seq;
        self.next_settlement_seq += 1;
        format!("as_mock_{seq}")
    }

    /// Queues a settlement; the mock's foreign savegame never polls, so its settlements are dropped.
    fn push_settlement(&mut self, dto: AnimalSettlementDto) {
        if dto.target_server_id == MOCK_FOREIGN_SERVER_ID {
            return;
        }
        self.settlements.push(MockAnimalSettlement { acked: false, dto });
    }

    /// Ends open listings whose time is up: an auction with a bid goes to its highest bidder,
    /// everything else returns to the seller with `LISTING_EXPIRED`.
    fn process_expirations(&mut self, now: i64) {
        for idx in 0..self.listings.len() {
            let rec = &self.listings[idx];
            if rec.status != ListingStatus::Open || rec.expires_at > now {
                continue;
            }
            if rec.high_bid.is_some() {
                self.listings[idx].status = ListingStatus::Sold;
                self.settle_auction_win(idx);
                continue;
            }
            self.listings[idx].status = ListingStatus::Expired;
            let dto = self.listings[idx].dto.clone();
            let settlement_id = self.next_settlement_id();
            self.push_settlement(AnimalSettlementDto {
                create_action_id: dto.create_action_id.clone(),
                animals: Some(dto.animals.clone()),
                ..settlement(
                    settlement_id,
                    "LISTING_EXPIRED",
                    (&dto.seller_server_id, dto.seller_farm_id),
                    &dto,
                    dto.price_factor,
                )
            });
        }
    }

    pub(super) fn snapshot(&mut self, server_id: Option<&str>) -> AnimalStateResponse {
        let now = now_unix_secs();
        self.process_expirations(now);
        let sid = server_id.map(str::trim).filter(|s| !s.is_empty());
        let is_own = |id: &str| sid.is_some_and(|s| s == id);

        let listings = self
            .listings
            .iter()
            .filter(|rec| rec.status == ListingStatus::Open)
            .map(|rec| {
                let mut dto = rec.dto.clone();
                dto.remaining_seconds = (rec.expires_at - now).max(0);
                // Like the backend: other savegames' ids are never sent (the create id contains it).
                if !is_own(&dto.seller_server_id) {
                    dto.seller_server_id.clear();
                    dto.create_action_id.clear();
                }
                if let Some(ref mut auction) = dto.auction {
                    if !is_own(&auction.high_bid_server_id) {
                        auction.high_bid_server_id.clear();
                        auction.high_bid_farm_id = 0;
                    }
                }
                dto
            })
            .collect();

        let mut action_results: Vec<_> = match sid {
            Some(s) => self
                .results
                .iter()
                .filter(|((owner, _), r)| owner == s && now - r.created_at <= RESULT_WINDOW_SECS)
                .map(|(_, r)| r.clone())
                .collect(),
            None => Vec::new(),
        };
        action_results.sort_by_key(|r| r.created_at);

        let settlements = match sid {
            Some(s) => self
                .settlements
                .iter()
                .filter(|rec| !rec.acked && rec.dto.target_server_id == s)
                .map(|rec| rec.dto.clone())
                .collect(),
            None => Vec::new(),
        };

        AnimalStateResponse {
            updated_at: now,
            listings,
            action_results: action_results.into_iter().map(|r| r.dto).collect(),
            settlements,
            server_secret: None,
        }
    }

    fn store_result(&mut self, server_id: &str, now: i64, dto: AnimalActionResultDto) {
        if self.results.len() >= 256 {
            if let Some(oldest) = self
                .results
                .iter()
                .min_by_key(|(_, r)| r.created_at)
                .map(|(k, _)| k.clone())
            {
                self.results.remove(&oldest);
            }
        }
        self.results.insert(
            (server_id.to_string(), dto.action_id.clone()),
            MockAnimalResult { created_at: now, dto },
        );
    }

    pub(super) fn apply_action(&mut self, now: i64, action: AnimalActionRequest) -> AnimalStateResponse {
        self.process_expirations(now);
        let action_id = action.action_id.trim().to_string();
        let server_id = action.server_id.trim().to_ascii_lowercase();

        // Idempotent replay: the stored result is returned again, nothing changes twice.
        if self.results.contains_key(&(server_id.clone(), action_id.clone())) {
            return self.snapshot(Some(&server_id));
        }

        let result = |status: &str, reason: &str| AnimalActionResultDto {
            action_id: action_id.clone(),
            sub_action: action.sub_action.as_str().to_string(),
            status: status.to_string(),
            reason: reason.to_string(),
            remote_id: action.remote_id.clone().unwrap_or_default(),
            create_action_id: String::new(),
            remaining_seconds: 0,
            animals: None,
        };

        let dto = match action.sub_action {
            AnimalSubAction::RequestSync => return self.snapshot(Some(&server_id)),
            AnimalSubAction::AckSettlement => {
                let ids = action.settlement_ids.clone().unwrap_or_default();
                for id in ids.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    for rec in &mut self.settlements {
                        if rec.dto.settlement_id == id && rec.dto.target_server_id == server_id {
                            rec.acked = true;
                        }
                    }
                }
                return self.snapshot(Some(&server_id));
            }
            AnimalSubAction::CreateListing => self.create_listing(now, &server_id, &action, result),
            AnimalSubAction::CancelListing => self.cancel_listing(now, &server_id, &action, result),
            AnimalSubAction::BuyListing => self.buy_listing(&server_id, &action, result),
            AnimalSubAction::PlaceBid => self.place_bid(now, &server_id, &action, result),
        };
        self.store_result(&server_id, now, dto);
        self.snapshot(Some(&server_id))
    }

    fn create_listing(
        &mut self,
        now: i64,
        server_id: &str,
        action: &AnimalActionRequest,
        result: impl Fn(&str, &str) -> AnimalActionResultDto,
    ) -> AnimalActionResultDto {
        let action_id = action.action_id.trim().to_string();
        let rejected = |reason: &str| AnimalActionResultDto {
            create_action_id: action_id.clone(),
            ..result("REJECTED", reason)
        };
        if self
            .blocked_creates
            .contains(&(server_id.to_string(), action_id.clone()))
        {
            return rejected("NOT_CREATED");
        }
        let farm_id = action.farm_id.unwrap_or(0);
        let price_factor = action.price_factor.unwrap_or(0.0);
        let hours = action.duration_hours.unwrap_or(0);
        let sale_mode = action
            .sale_mode
            .as_deref()
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "FIXED".to_string());
        let animals = match action.animals.clone() {
            Some(a) if a.is_valid() => a,
            _ => return rejected("INVALID_REQUEST"),
        };
        let auction = match sale_mode.as_str() {
            "FIXED" if (0.80..=2.00).contains(&price_factor) && (1..=168).contains(&hours) => None,
            "AUCTION" if self.auctions_supported => {
                match auctions::new_auction(price_factor, action.buy_now_factor.unwrap_or(0.0), hours) {
                    Some(auction) => Some(auction),
                    None => return rejected("INVALID_REQUEST"),
                }
            }
            _ => return rejected("INVALID_REQUEST"),
        };
        if farm_id <= 0 {
            return rejected("INVALID_REQUEST");
        }
        let open_of_farm = self
            .listings
            .iter()
            .filter(|l| {
                l.status == ListingStatus::Open
                    && l.dto.seller_server_id == server_id
                    && l.dto.seller_farm_id == farm_id
            })
            .count();
        if open_of_farm >= MAX_OPEN_LISTINGS_PER_FARM {
            return rejected("LIMIT_REACHED");
        }

        let seq = self.next_listing_seq;
        self.next_listing_seq += 1;
        let remote_id = format!("mock_a_{seq}");
        let secs = i64::from(hours) * 3_600;
        let seller_name = action
            .farm_name
            .as_deref()
            .and_then(sanitize_market_name)
            .unwrap_or_else(|| format!("Farm #{farm_id}"));
        self.listings.push(MockAnimalListing {
            dto: OnlineAnimalListingDto {
                remote_id: remote_id.clone(),
                create_action_id: action_id.clone(),
                sale_mode,
                seller_server_id: server_id.to_string(),
                seller_farm_id: farm_id,
                seller_name,
                price_factor,
                remaining_seconds: secs,
                status: "OPEN".to_string(),
                animals,
                auction,
            },
            expires_at: now + secs,
            status: ListingStatus::Open,
            high_bid: None,
        });
        AnimalActionResultDto {
            remote_id,
            create_action_id: action_id,
            remaining_seconds: secs,
            ..result("ACCEPTED", "")
        }
    }

    fn cancel_listing(
        &mut self,
        now: i64,
        server_id: &str,
        action: &AnimalActionRequest,
        result: impl Fn(&str, &str) -> AnimalActionResultDto,
    ) -> AnimalActionResultDto {
        let remote_id = action.remote_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let create_id = action
            .create_action_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let found = match (remote_id, create_id) {
            (Some(rid), _) => self.listings.iter().position(|l| l.dto.remote_id == rid),
            (None, Some(cid)) => self
                .listings
                .iter()
                .position(|l| l.dto.seller_server_id == server_id && l.dto.create_action_id == cid),
            (None, None) => return result("REJECTED", "INVALID_REQUEST"),
        };

        let Some(idx) = found else {
            return match create_id.filter(|_| remote_id.is_none()) {
                // Never created (or its create was rejected): block the id for good.
                Some(cid) => {
                    self.blocked_creates
                        .insert((server_id.to_string(), cid.to_string()));
                    AnimalActionResultDto {
                        create_action_id: cid.to_string(),
                        ..result("ACCEPTED", "NOT_CREATED")
                    }
                }
                None => result("REJECTED", "LISTING_NOT_FOUND"),
            };
        };

        let rec = &mut self.listings[idx];
        let answer = AnimalActionResultDto {
            remote_id: rec.dto.remote_id.clone(),
            create_action_id: rec.dto.create_action_id.clone(),
            ..result("REJECTED", "")
        };
        if rec.dto.seller_server_id != server_id
            || action.farm_id.is_some_and(|f| f != rec.dto.seller_farm_id)
        {
            return AnimalActionResultDto {
                reason: "NOT_OWNER".to_string(),
                create_action_id: String::new(),
                ..answer
            };
        }
        match rec.status {
            ListingStatus::Sold => AnimalActionResultDto {
                reason: "LISTING_SOLD".to_string(),
                ..answer
            },
            ListingStatus::Expired => AnimalActionResultDto {
                reason: "EXPIRED".to_string(),
                ..answer
            },
            // Spec Section 3.8: an auction with bids cannot be withdrawn.
            ListingStatus::Open if rec.high_bid.is_some() => AnimalActionResultDto {
                reason: "AUCTION_HAS_BIDS".to_string(),
                ..answer
            },
            // A repeated cancel answers again with the animals: the first answer may have been lost.
            ListingStatus::Open | ListingStatus::Cancelled => {
                rec.status = ListingStatus::Cancelled;
                rec.expires_at = rec.expires_at.min(now);
                AnimalActionResultDto {
                    status: "ACCEPTED".to_string(),
                    animals: Some(rec.dto.animals.clone()),
                    ..answer
                }
            }
        }
    }

    fn buy_listing(
        &mut self,
        server_id: &str,
        action: &AnimalActionRequest,
        result: impl Fn(&str, &str) -> AnimalActionResultDto,
    ) -> AnimalActionResultDto {
        let farm_id = action.farm_id.unwrap_or(0);
        let Some(rid) = action.remote_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return result("REJECTED", "INVALID_REQUEST");
        };
        if farm_id <= 0 {
            return result("REJECTED", "INVALID_REQUEST");
        }
        let Some(idx) = self.listings.iter().position(|l| l.dto.remote_id == rid) else {
            return result("REJECTED", "LISTING_NOT_FOUND");
        };
        let rec = &self.listings[idx];
        let reason = match rec.status {
            ListingStatus::Sold => Some("LISTING_SOLD"),
            ListingStatus::Expired => Some("EXPIRED"),
            ListingStatus::Cancelled => Some("LISTING_NOT_FOUND"),
            ListingStatus::Open
                if rec.dto.seller_server_id == server_id && rec.dto.seller_farm_id == farm_id =>
            {
                Some("OWN_LISTING")
            }
            ListingStatus::Open => None,
        };
        if let Some(reason) = reason {
            return result("REJECTED", reason);
        }
        // Buy-now on an auction (Spec Section 3.8): ends it at the buy-now factor.
        if self.listings[idx].dto.auction.is_some() {
            if let Err(reason) = self.end_auction_by_buy_now(idx) {
                return result("REJECTED", reason);
            }
        }

        self.listings[idx].status = ListingStatus::Sold;
        let listing = self.listings[idx].dto.clone();
        let buyer_name = action
            .farm_name
            .as_deref()
            .and_then(sanitize_market_name)
            .unwrap_or_else(|| format!("Farm #{farm_id}"));
        let bought_id = self.next_settlement_id();
        self.push_settlement(AnimalSettlementDto {
            buy_action_id: action.action_id.trim().to_string(),
            seller_name: listing.seller_name.clone(),
            animals: Some(listing.animals.clone()),
            ..settlement(bought_id, "LISTING_BOUGHT", (server_id, farm_id), &listing, listing.price_factor)
        });
        self.push_sold_settlement(&listing, &buyer_name);
        AnimalActionResultDto {
            animals: Some(listing.animals),
            ..result("ACCEPTED", "")
        }
    }

    fn push_sold_settlement(&mut self, listing: &OnlineAnimalListingDto, buyer_name: &str) {
        let settlement_id = self.next_settlement_id();
        self.push_settlement(AnimalSettlementDto {
            create_action_id: listing.create_action_id.clone(),
            buyer_name: buyer_name.to_string(),
            ..settlement(
                settlement_id,
                "LISTING_SOLD",
                (&listing.seller_server_id, listing.seller_farm_id),
                listing,
                listing.price_factor,
            )
        });
    }

    /// A foreign farm buys every own fixed-price listing (`LISTING_SOLD`), bids on every own auction
    /// and outbids the savegame on foreign auctions; a fresh foreign listing appears.
    fn simulate_activity(&mut self, now: i64) -> String {
        self.process_expirations(now);
        let own_open: Vec<usize> = self
            .listings
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                l.status == ListingStatus::Open
                    && l.dto.auction.is_none()
                    && l.dto.seller_server_id != MOCK_FOREIGN_SERVER_ID
            })
            .map(|(i, _)| i)
            .collect();
        for &idx in &own_open {
            self.listings[idx].status = ListingStatus::Sold;
            let listing = self.listings[idx].dto.clone();
            self.push_sold_settlement(&listing, "Hof Nordwind [Mock]");
        }
        let bids = self.simulate_foreign_bids(now);
        let seq = self.next_listing_seq;
        self.next_listing_seq += 1;
        let animals = if seq % 2 == 0 { gray_horse() } else { holstein_herd() };
        self.listings
            .push(foreign_listing(seq, animals, 1.15, now + 172_800));
        format!(
            "animals_sold={}, auction_bids={bids}, new_animal_listings=1",
            own_open.len()
        )
    }
}

impl LocalMockBackend {
    /// Enables or disables `animals_supported` in Mock mode.
    pub fn set_simulated_animals_supported(&self, supported: bool) {
        if let Ok(mut guard) = self.state.lock() {
            guard.animals.supported = supported;
        }
    }

    /// Enables or disables `animal_auctions_supported` (Spec Section 3.8) in Mock mode.
    pub fn set_simulated_animal_auctions_supported(&self, supported: bool) {
        if let Ok(mut guard) = self.state.lock() {
            guard.animals.auctions_supported = supported;
        }
    }

    /// Lets every open animal listing end now: `LISTING_EXPIRED` for own listings without a bid,
    /// the auction win (`LISTING_BOUGHT` / `LISTING_SOLD`) where a bid stands.
    pub fn expire_all_animal_listings(&self) {
        if let Ok(mut guard) = self.state.lock() {
            let past = now_unix_secs() - 1;
            for rec in &mut guard.animals.listings {
                if rec.status == ListingStatus::Open {
                    rec.expires_at = past;
                }
            }
            guard.animals.process_expirations(past + 1);
        }
    }

    /// Simulates foreign buyers, bidders and sellers on the animal market in Developer Mock mode.
    pub fn simulate_animal_activity(&self) -> String {
        match self.state.lock() {
            Ok(mut guard) => guard.animals.simulate_activity(now_unix_secs()),
            Err(_) => "mutex poisoned".to_string(),
        }
    }

    pub(super) fn animals_snapshot_locked(
        guard: &mut MockState,
        server_id: Option<&str>,
    ) -> AnimalStateResponse {
        guard.animals.snapshot(server_id)
    }
}
