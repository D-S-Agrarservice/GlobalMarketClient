//! Online animal auctions of the Mock backend (Spec Section 3.8): bids, outbid and raise refunds,
//! the late-bid extension, buy-now and the auction win. Each auction holds at most one active bid,
//! the highest; every lower bid has already been refunded with `BID_REFUND`.

use super::{settlement, ListingStatus, MockAnimalListing, MockAnimalMarket, MOCK_FOREIGN_SERVER_ID};
use crate::api::types::{
    animal_factor_in_range, is_valid_animal_auction, AnimalActionRequest, AnimalActionResultDto,
    AnimalAuctionDto, AnimalSettlementDto, AnimalsDto, ANIMAL_AUCTION_FACTOR_MAX,
    ANIMAL_AUCTION_LATE_BID_SECS, ANIMAL_AUCTION_MIN_INCREMENT, ANIMAL_FACTOR_EPSILON,
};
use crate::bridge::xml::sanitize_market_name;

/// Active bids per farm, over all auctions.
const MAX_ACTIVE_BIDS_PER_FARM: usize = 20;
/// Name of the foreign bidder in the simulation.
const FOREIGN_BIDDER_NAME: &str = "Hof Nordwind [Mock]";

/// The active (highest) bid of an auction.
#[derive(Debug, Clone)]
pub(super) struct MockBid {
    server_id: String,
    farm_id: i32,
    farm_name: String,
    action_id: String,
    factor: f64,
}

impl MockBid {
    fn is_from(&self, server_id: &str, farm_id: i32) -> bool {
        self.server_id == server_id && self.farm_id == farm_id
    }
}

fn round_factor(factor: f64) -> f64 {
    (factor * 10_000.0).round() / 10_000.0
}

/// Auction state of a new listing, `None` if start, buy-now or duration break Spec Section 3.8.
pub(super) fn new_auction(start_factor: f64, buy_now_factor: f64, duration_hours: i32) -> Option<AnimalAuctionDto> {
    if !is_valid_animal_auction(start_factor, buy_now_factor, duration_hours) {
        return None;
    }
    let buy_now_factor = round_factor(buy_now_factor.max(0.0));
    Some(AnimalAuctionDto {
        start_factor: round_factor(start_factor),
        buy_now_factor,
        buy_now_available: buy_now_factor > 0.0,
        high_factor: 0.0,
        bid_count: 0,
        high_bid_server_id: String::new(),
        high_bid_farm_id: 0,
    })
}

/// A foreign savegame's auction without bids for the sample board.
pub(super) fn foreign_auction(
    seq: u64,
    animals: AnimalsDto,
    start_factor: f64,
    buy_now_factor: f64,
    expires_at: i64,
) -> MockAnimalListing {
    let mut rec = super::foreign_listing(seq, animals, start_factor, expires_at);
    rec.dto.sale_mode = "AUCTION".to_string();
    rec.dto.seller_name = "Südhof [Mock EU]".to_string();
    rec.dto.auction = new_auction(start_factor, buy_now_factor, 24);
    rec
}

/// Lowest bid the auction accepts now: the start without a bid, otherwise highest bid + 0.05.
fn min_bid(auction: &AnimalAuctionDto) -> f64 {
    if auction.bid_count == 0 {
        auction.start_factor
    } else {
        round_factor(auction.high_factor + ANIMAL_AUCTION_MIN_INCREMENT)
    }
}

/// `true` when `factor` is a valid bid that stays below an available buy-now price.
fn bid_in_range(auction: &AnimalAuctionDto, factor: f64) -> bool {
    animal_factor_in_range(factor, 0.0, ANIMAL_AUCTION_FACTOR_MAX)
        && !(auction.buy_now_available && factor >= auction.buy_now_factor - ANIMAL_FACTOR_EPSILON)
}

impl MockAnimalMarket {
    /// `PLACE_BID` (Spec Section 3.8).
    pub(super) fn place_bid(
        &mut self,
        now: i64,
        server_id: &str,
        action: &AnimalActionRequest,
        result: impl Fn(&str, &str) -> AnimalActionResultDto,
    ) -> AnimalActionResultDto {
        if !self.auctions_supported {
            return result("REJECTED", "UNKNOWN_SUB_ACTION");
        }
        let farm_id = action.farm_id.unwrap_or(0);
        let rid = action.remote_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let (Some(rid), Some(factor)) = (rid, action.bid_factor.filter(|f| f.is_finite())) else {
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
            ListingStatus::Sold | ListingStatus::Expired => Some("EXPIRED"),
            ListingStatus::Cancelled => Some("LISTING_NOT_FOUND"),
            ListingStatus::Open => None,
        };
        if let Some(reason) = reason {
            return result("REJECTED", reason);
        }
        let Some(auction) = rec.dto.auction.clone() else {
            return result("REJECTED", "NOT_AN_AUCTION");
        };
        if rec.dto.seller_server_id == server_id && rec.dto.seller_farm_id == farm_id {
            return result("REJECTED", "OWN_LISTING");
        }
        let factor = round_factor(factor);
        if factor < min_bid(&auction) - ANIMAL_FACTOR_EPSILON {
            return result("REJECTED", "BID_TOO_LOW");
        }
        if !bid_in_range(&auction, factor) {
            return result("REJECTED", "INVALID_REQUEST");
        }
        let raising = rec.high_bid.as_ref().is_some_and(|b| b.is_from(server_id, farm_id));
        let active_bids = self
            .listings
            .iter()
            .filter(|l| {
                l.status == ListingStatus::Open
                    && l.high_bid.as_ref().is_some_and(|b| b.is_from(server_id, farm_id))
            })
            .count();
        if !raising && active_bids >= MAX_ACTIVE_BIDS_PER_FARM {
            return result("REJECTED", "LIMIT_REACHED");
        }

        let farm_name = action
            .farm_name
            .as_deref()
            .and_then(sanitize_market_name)
            .unwrap_or_else(|| format!("Farm #{farm_id}"));
        let bid = MockBid {
            server_id: server_id.to_string(),
            farm_id,
            farm_name,
            action_id: action.action_id.trim().to_string(),
            factor,
        };
        let remaining = self.accept_bid(idx, now, bid, if raising { "RAISED" } else { "OUTBID" });
        AnimalActionResultDto {
            remaining_seconds: remaining,
            ..result("ACCEPTED", "")
        }
    }

    /// Makes `bid` the auction's highest bid, refunds the previous one with `refund_reason` and
    /// applies the late-bid extension. Returns the seconds left.
    fn accept_bid(&mut self, idx: usize, now: i64, bid: MockBid, refund_reason: &str) -> i64 {
        self.refund_high_bid(idx, refund_reason);
        let rec = &mut self.listings[idx];
        if let Some(ref mut auction) = rec.dto.auction {
            auction.high_factor = bid.factor;
            auction.bid_count += 1;
            auction.high_bid_server_id = bid.server_id.clone();
            auction.high_bid_farm_id = bid.farm_id;
        }
        rec.dto.price_factor = bid.factor;
        rec.high_bid = Some(bid);
        if rec.expires_at - now < ANIMAL_AUCTION_LATE_BID_SECS {
            rec.expires_at = now + ANIMAL_AUCTION_LATE_BID_SECS;
        }
        (rec.expires_at - now).max(0)
    }

    /// Ends the active bid of an auction with `BID_REFUND`.
    fn refund_high_bid(&mut self, idx: usize, reason: &str) {
        let Some(bid) = self.listings[idx].high_bid.take() else {
            return;
        };
        if let Some(ref mut auction) = self.listings[idx].dto.auction {
            auction.high_bid_server_id.clear();
            auction.high_bid_farm_id = 0;
        }
        let listing = self.listings[idx].dto.clone();
        let settlement_id = self.next_settlement_id();
        self.push_settlement(AnimalSettlementDto {
            bid_action_id: bid.action_id,
            reason: reason.to_string(),
            seller_name: listing.seller_name.clone(),
            ..settlement(settlement_id, "BID_REFUND", (&bid.server_id, bid.farm_id), &listing, bid.factor)
        });
    }

    /// Hands an auction that ran out with a bid to its highest bidder: `LISTING_BOUGHT` for the
    /// winner (`buy_action_id` = the winning `PLACE_BID`) and `LISTING_SOLD` for the seller.
    pub(super) fn settle_auction_win(&mut self, idx: usize) {
        let Some(bid) = self.listings[idx].high_bid.take() else {
            return;
        };
        self.listings[idx].dto.price_factor = bid.factor;
        let listing = self.listings[idx].dto.clone();
        let bought_id = self.next_settlement_id();
        self.push_settlement(AnimalSettlementDto {
            buy_action_id: bid.action_id.clone(),
            seller_name: listing.seller_name.clone(),
            animals: Some(listing.animals.clone()),
            ..settlement(bought_id, "LISTING_BOUGHT", (&bid.server_id, bid.farm_id), &listing, bid.factor)
        });
        self.push_sold_settlement(&listing, &bid.farm_name);
    }

    /// Buy-now through `BUY_LISTING`: refunds the active bid (`AUCTION_ENDED`) and sets the price to
    /// the buy-now factor. The caller books the sale as for a fixed-price listing.
    pub(super) fn end_auction_by_buy_now(&mut self, idx: usize) -> Result<(), &'static str> {
        let Some(auction) = self.listings[idx].dto.auction.clone() else {
            return Ok(());
        };
        if !auction.buy_now_available || auction.buy_now_factor <= 0.0 {
            return Err("BUY_NOW_UNAVAILABLE");
        }
        self.refund_high_bid(idx, "AUCTION_ENDED");
        let rec = &mut self.listings[idx];
        rec.dto.price_factor = auction.buy_now_factor;
        if let Some(ref mut a) = rec.dto.auction {
            a.high_factor = auction.buy_now_factor;
            a.buy_now_available = false;
        }
        Ok(())
    }

    /// The foreign farm bids the minimum on every own open auction and on every foreign auction
    /// the savegame leads (an `OUTBID` refund for the player). Returns the number of bids.
    pub(super) fn simulate_foreign_bids(&mut self, now: i64) -> usize {
        let targets: Vec<usize> = self
            .listings
            .iter()
            .enumerate()
            .filter(|(_, l)| l.status == ListingStatus::Open && l.dto.auction.is_some())
            .filter(|(_, l)| {
                let own_auction = l.dto.seller_server_id != MOCK_FOREIGN_SERVER_ID;
                let player_leads = l
                    .high_bid
                    .as_ref()
                    .is_some_and(|b| b.server_id != MOCK_FOREIGN_SERVER_ID);
                own_auction || player_leads
            })
            .map(|(i, _)| i)
            .collect();
        let mut placed = 0;
        for idx in targets {
            let Some(auction) = self.listings[idx].dto.auction.clone() else {
                continue;
            };
            let factor = min_bid(&auction);
            if !bid_in_range(&auction, factor) {
                continue;
            }
            let seq = self.next_listing_seq;
            self.next_listing_seq += 1;
            let bid = MockBid {
                server_id: MOCK_FOREIGN_SERVER_ID.to_string(),
                farm_id: 3,
                farm_name: FOREIGN_BIDDER_NAME.to_string(),
                action_id: format!("{MOCK_FOREIGN_SERVER_ID}_9000_{seq}"),
                factor,
            };
            self.accept_bid(idx, now, bid, "OUTBID");
            placed += 1;
        }
        placed
    }
}
