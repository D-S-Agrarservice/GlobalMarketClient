//! Stage 4 animal market routes (Spec Section 3.7, `D-S-Agrarservice/GlobalMarketServer#28`):
//! `GET /api/v1/animals/state` and `POST /api/v1/animals/actions`. Mirrors the vehicle routes; only
//! the `animals` payload differs. Online auctions (Spec Section 3.8) add `PLACE_BID`, the auction
//! fields of a listing and the `BID_REFUND` settlement fields.

use super::{
    clamp_farm_id, de_i64_lenient, de_string_lenient, default_one_f64, extract_etag, finite_or,
    format_reqwest_error, map_error_response, upper_or, FastApiBackend,
};
use crate::api::types::{
    AnimalActionRequest, AnimalActionResultDto, AnimalAuctionDto, AnimalSettlementDto,
    AnimalStateResponse, AnimalsDto, OnlineAnimalListingDto, ServerSecret,
};
use crate::api::ApiError;
use reqwest::header::IF_NONE_MATCH;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub(super) struct CachedAnimalState {
    server_id: Option<String>,
    etag: String,
    state: AnimalStateResponse,
}

/// `animals` object on the wire. `extra` values are text; numbers or booleans sent by a lenient
/// backend become text, anything else is dropped.
#[derive(Debug, Serialize, Deserialize)]
struct WireAnimals {
    #[serde(default, alias = "subType", deserialize_with = "de_string_lenient")]
    sub_type: String,
    #[serde(default, rename = "type", deserialize_with = "de_string_lenient")]
    animal_type: String,
    #[serde(default, alias = "numAnimals", deserialize_with = "de_i64_lenient")]
    num_animals: i64,
    #[serde(default, deserialize_with = "de_i64_lenient")]
    age: i64,
    #[serde(default, deserialize_with = "de_i64_lenient")]
    health: i64,
    #[serde(default, deserialize_with = "de_i64_lenient")]
    reproduction: i64,
    #[serde(default, deserialize_with = "de_extra_lenient")]
    extra: BTreeMap<String, String>,
}

fn de_extra_lenient<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    let raw = Option::<serde_json::Map<String, serde_json::Value>>::deserialize(de)?;
    Ok(raw
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| {
            let text = match v {
                serde_json::Value::String(s) => s,
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                _ => return None,
            };
            Some((k, text))
        })
        .collect())
}

impl From<WireAnimals> for AnimalsDto {
    fn from(a: WireAnimals) -> Self {
        Self {
            sub_type: a.sub_type.trim().to_string(),
            animal_type: a.animal_type.trim().to_string(),
            num_animals: a.num_animals,
            age: a.age,
            health: a.health,
            reproduction: a.reproduction,
            extra: a.extra,
        }
    }
}

impl From<&AnimalsDto> for WireAnimals {
    fn from(a: &AnimalsDto) -> Self {
        Self {
            sub_type: a.sub_type.trim().to_string(),
            animal_type: a.animal_type.trim().to_string(),
            num_animals: a.num_animals,
            age: a.age,
            health: a.health,
            reproduction: a.reproduction,
            extra: a.extra.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
struct WireAnimalActionPayload<'a> {
    sub_action: &'a str,
    action_id: &'a str,
    server_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    farm_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    farm_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    create_action_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sale_mode: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    price_factor: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_hours: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settlement_ids: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    buy_now_factor: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bid_factor: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    animals: Option<WireAnimals>,
}

#[derive(Debug, Deserialize)]
struct WireAnimalListing {
    #[serde(alias = "remoteId", alias = "id", deserialize_with = "de_string_lenient")]
    remote_id: String,
    #[serde(default, alias = "createActionId", deserialize_with = "de_string_lenient")]
    create_action_id: String,
    #[serde(default, alias = "saleMode", deserialize_with = "de_string_lenient")]
    sale_mode: String,
    #[serde(default, alias = "sellerServerId", deserialize_with = "de_string_lenient")]
    seller_server_id: String,
    #[serde(default, alias = "sellerFarmId", deserialize_with = "de_i64_lenient")]
    seller_farm_id: i64,
    #[serde(default, alias = "sellerName", deserialize_with = "de_string_lenient")]
    seller_name: String,
    #[serde(default = "default_one_f64", alias = "priceFactor")]
    price_factor: f64,
    #[serde(default, alias = "remainingSeconds", deserialize_with = "de_i64_lenient")]
    remaining_seconds: i64,
    #[serde(default, deserialize_with = "de_string_lenient")]
    status: String,
    #[serde(default)]
    animals: Option<WireAnimals>,
    // Auction fields (Spec Section 3.8), only read for `sale_mode == "AUCTION"`.
    #[serde(default, alias = "startFactor")]
    start_factor: Option<f64>,
    #[serde(default, alias = "buyNowFactor")]
    buy_now_factor: Option<f64>,
    #[serde(default, alias = "buyNowAvailable")]
    buy_now_available: Option<bool>,
    #[serde(default, alias = "highFactor")]
    high_factor: Option<f64>,
    #[serde(default, alias = "bidCount", deserialize_with = "de_i64_lenient")]
    bid_count: i64,
    #[serde(default, alias = "highBidServerId", deserialize_with = "de_string_lenient")]
    high_bid_server_id: String,
    #[serde(default, alias = "highBidFarmId", deserialize_with = "de_i64_lenient")]
    high_bid_farm_id: i64,
}

impl WireAnimalListing {
    /// Auction state of an `AUCTION` listing; `None` for fixed-price listings.
    fn auction(&self, sale_mode: &str, price_factor: f64) -> Option<AnimalAuctionDto> {
        if sale_mode != "AUCTION" {
            return None;
        }
        let factor = |v: Option<f64>, fallback: f64| finite_or(v.unwrap_or(fallback), fallback).max(0.0);
        let buy_now_factor = factor(self.buy_now_factor, 0.0);
        Some(AnimalAuctionDto {
            start_factor: factor(self.start_factor, price_factor),
            buy_now_factor,
            buy_now_available: self.buy_now_available.unwrap_or(buy_now_factor > 0.0),
            high_factor: factor(self.high_factor, 0.0),
            bid_count: self.bid_count.max(0),
            high_bid_server_id: self.high_bid_server_id.trim().to_string(),
            high_bid_farm_id: clamp_farm_id(self.high_bid_farm_id),
        })
    }
}

#[derive(Debug, Deserialize)]
struct WireAnimalActionResult {
    #[serde(alias = "actionId", deserialize_with = "de_string_lenient")]
    action_id: String,
    #[serde(default, alias = "subAction", deserialize_with = "de_string_lenient")]
    sub_action: String,
    #[serde(default, deserialize_with = "de_string_lenient")]
    status: String,
    #[serde(default, deserialize_with = "de_string_lenient")]
    reason: String,
    #[serde(default, alias = "remoteId", deserialize_with = "de_string_lenient")]
    remote_id: String,
    #[serde(default, alias = "createActionId", deserialize_with = "de_string_lenient")]
    create_action_id: String,
    #[serde(default, alias = "remainingSeconds", deserialize_with = "de_i64_lenient")]
    remaining_seconds: i64,
    #[serde(default)]
    animals: Option<WireAnimals>,
}

#[derive(Debug, Deserialize)]
struct WireAnimalSettlement {
    #[serde(alias = "settlementId", alias = "id", deserialize_with = "de_string_lenient")]
    settlement_id: String,
    #[serde(default, rename = "type", alias = "settlementType", deserialize_with = "de_string_lenient")]
    settlement_type: String,
    #[serde(default, alias = "targetServerId", deserialize_with = "de_string_lenient")]
    target_server_id: String,
    #[serde(default, alias = "targetFarmId", deserialize_with = "de_i64_lenient")]
    target_farm_id: i64,
    #[serde(default, alias = "remoteId", deserialize_with = "de_string_lenient")]
    remote_id: String,
    #[serde(default, alias = "createActionId", deserialize_with = "de_string_lenient")]
    create_action_id: String,
    #[serde(default, alias = "buyActionId", deserialize_with = "de_string_lenient")]
    buy_action_id: String,
    #[serde(default = "default_one_f64", alias = "priceFactor")]
    price_factor: f64,
    #[serde(default, alias = "buyerName", deserialize_with = "de_string_lenient")]
    buyer_name: String,
    #[serde(default, alias = "sellerName", deserialize_with = "de_string_lenient")]
    seller_name: String,
    #[serde(default, alias = "bidActionId", deserialize_with = "de_string_lenient")]
    bid_action_id: String,
    #[serde(default, deserialize_with = "de_string_lenient")]
    reason: String,
    #[serde(default)]
    animals: Option<WireAnimals>,
}

#[derive(Deserialize)]
struct WireAnimalState {
    #[serde(default, deserialize_with = "de_i64_lenient")]
    updated_at: i64,
    #[serde(default)]
    listings: Vec<WireAnimalListing>,
    #[serde(default, alias = "actionResults")]
    action_results: Vec<WireAnimalActionResult>,
    #[serde(default)]
    settlements: Vec<WireAnimalSettlement>,
    #[serde(default, alias = "serverSecret")]
    server_secret: Option<String>,
}

impl From<WireAnimalState> for AnimalStateResponse {
    fn from(wire: WireAnimalState) -> Self {
        Self {
            updated_at: wire.updated_at,
            server_secret: wire.server_secret.as_deref().and_then(ServerSecret::parse),
            // Listings without animals are useless for the mod; masked `""` ids stay as they are.
            listings: wire
                .listings
                .into_iter()
                .filter(|l| !l.remote_id.trim().is_empty())
                .filter_map(|mut l| {
                    let animals = AnimalsDto::from(l.animals.take()?);
                    let sale_mode = upper_or(&l.sale_mode, "FIXED");
                    let price_factor = finite_or(l.price_factor, 1.0);
                    let auction = l.auction(&sale_mode, price_factor);
                    Some(OnlineAnimalListingDto {
                        remote_id: l.remote_id.trim().to_string(),
                        create_action_id: l.create_action_id.trim().to_string(),
                        sale_mode,
                        seller_server_id: l.seller_server_id.trim().to_string(),
                        seller_farm_id: clamp_farm_id(l.seller_farm_id),
                        seller_name: l.seller_name.trim().to_string(),
                        price_factor,
                        remaining_seconds: l.remaining_seconds.max(0),
                        status: upper_or(&l.status, "OPEN"),
                        animals,
                        auction,
                    })
                })
                .collect(),
            action_results: wire
                .action_results
                .into_iter()
                .filter(|r| !r.action_id.trim().is_empty())
                .map(|r| AnimalActionResultDto {
                    action_id: r.action_id.trim().to_string(),
                    sub_action: r.sub_action.trim().to_ascii_uppercase(),
                    status: upper_or(&r.status, "REJECTED"),
                    reason: r.reason.trim().to_string(),
                    remote_id: r.remote_id.trim().to_string(),
                    create_action_id: r.create_action_id.trim().to_string(),
                    remaining_seconds: r.remaining_seconds.max(0),
                    animals: r.animals.map(AnimalsDto::from),
                })
                .collect(),
            settlements: wire
                .settlements
                .into_iter()
                .filter(|s| !s.settlement_id.trim().is_empty())
                .map(|s| AnimalSettlementDto {
                    settlement_id: s.settlement_id.trim().to_string(),
                    settlement_type: s.settlement_type.trim().to_ascii_uppercase(),
                    target_server_id: s.target_server_id.trim().to_string(),
                    target_farm_id: clamp_farm_id(s.target_farm_id),
                    remote_id: s.remote_id.trim().to_string(),
                    create_action_id: s.create_action_id.trim().to_string(),
                    buy_action_id: s.buy_action_id.trim().to_string(),
                    price_factor: finite_or(s.price_factor, 1.0),
                    buyer_name: s.buyer_name.trim().to_string(),
                    seller_name: s.seller_name.trim().to_string(),
                    bid_action_id: s.bid_action_id.trim().to_string(),
                    reason: s.reason.trim().to_ascii_uppercase(),
                    animals: s.animals.map(AnimalsDto::from),
                })
                .collect(),
        }
    }
}

/// Factors go out with at most four decimals, like the vehicle market's `price_factor`.
fn round_factor(factor: Option<f64>) -> Option<f64> {
    factor
        .filter(|f| f.is_finite())
        .map(|f| (f * 10_000.0).round() / 10_000.0)
}

impl FastApiBackend {
    fn store_or_clear_animal_etag(
        &self,
        server_id: Option<String>,
        etag_opt: Option<String>,
        state: &AnimalStateResponse,
    ) {
        if let Ok(mut guard) = self.animal_etag_cache.lock() {
            *guard = match etag_opt {
                Some(etag) if !etag.is_empty() => Some(CachedAnimalState {
                    server_id,
                    etag,
                    state: AnimalStateResponse {
                        server_secret: None,
                        ..state.clone()
                    },
                }),
                _ => None,
            };
        }
    }

    pub(super) fn fetch_animals_state_impl(
        &self,
        server_id: Option<&str>,
        server_secret: Option<&ServerSecret>,
    ) -> Result<AnimalStateResponse, ApiError> {
        let clean_sid = server_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let url = self.endpoint("/api/v1/animals/state");
        let cached_snapshot = self
            .animal_etag_cache
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .filter(|c| c.server_id == clean_sid);

        let mut req = match clean_sid {
            Some(ref sid) => self
                .apply_board_headers(self.client.get(url), sid, server_secret)
                .query(&[("server_id", sid.as_str())]),
            None => self.apply_auth_header(self.client.get(url)),
        };
        if let Some(ref cached) = cached_snapshot {
            req = req.header(IF_NONE_MATCH, &cached.etag);
        }

        let (etag_opt, state, was_not_modified) = self.runtime.block_on(async move {
            let resp = self
                .execute(req)
                .await
                .map_err(|e| ApiError::Network(format_reqwest_error(&e)))?;
            if resp.status() == StatusCode::NOT_FOUND
                || resp.status() == StatusCode::NOT_IMPLEMENTED
            {
                return Err(ApiError::NotSupported(format!("HTTP {}", resp.status())));
            }
            if resp.status() == StatusCode::NOT_MODIFIED {
                if let Some(cached) = cached_snapshot {
                    return Ok((Some(cached.etag), cached.state, true));
                }
                return Err(ApiError::Network(
                    "Received HTTP 304 Not Modified without local animals ETag cache".to_string(),
                ));
            }
            if !resp.status().is_success() {
                return Err(map_error_response(resp, false).await);
            }
            let etag = extract_etag(resp.headers());
            let wire: WireAnimalState = resp
                .json()
                .await
                .map_err(|e| ApiError::Validation(e.to_string()))?;
            Ok((etag, AnimalStateResponse::from(wire), false))
        })?;

        if let Some(ref sid) = clean_sid {
            self.remember_savegame_identity(sid, state.server_secret.as_ref().or(server_secret));
        }
        if !was_not_modified {
            self.store_or_clear_animal_etag(clean_sid, etag_opt, &state);
        }
        Ok(state)
    }

    pub(super) fn submit_animal_action_impl(
        &self,
        action: AnimalActionRequest,
        server_secret: Option<&ServerSecret>,
    ) -> Result<AnimalStateResponse, ApiError> {
        let action_id = action.action_id.trim();
        let server_id = action.server_id.trim();
        if action_id.is_empty() || server_id.is_empty() {
            return Err(ApiError::Validation(
                "Invalid AnimalActionRequest: action_id and server_id are required".to_string(),
            ));
        }
        let non_empty = |v: &Option<String>| -> Option<String> {
            v.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        };
        let (farm_name, remote_id, create_action_id, sale_mode, settlement_ids) = (
            non_empty(&action.farm_name),
            non_empty(&action.remote_id),
            non_empty(&action.create_action_id),
            non_empty(&action.sale_mode).map(|s| s.to_ascii_uppercase()),
            non_empty(&action.settlement_ids),
        );
        let payload = WireAnimalActionPayload {
            sub_action: action.sub_action.as_str(),
            action_id,
            server_id,
            farm_id: action.farm_id.filter(|&id| id > 0),
            farm_name: farm_name.as_deref(),
            remote_id: remote_id.as_deref(),
            create_action_id: create_action_id.as_deref(),
            sale_mode: sale_mode.as_deref(),
            price_factor: round_factor(action.price_factor),
            duration_hours: action.duration_hours,
            settlement_ids: settlement_ids.as_deref(),
            buy_now_factor: round_factor(action.buy_now_factor),
            bid_factor: round_factor(action.bid_factor),
            animals: action.animals.as_ref().map(WireAnimals::from),
        };

        let url = self.endpoint("/api/v1/animals/actions");
        let req =
            self.apply_board_headers(self.client.post(url).json(&payload), server_id, server_secret);
        let (etag_opt, state) = self.runtime.block_on(async move {
            let resp = self
                .execute(req)
                .await
                .map_err(|e| ApiError::Network(format_reqwest_error(&e)))?;
            if resp.status() == StatusCode::NOT_FOUND
                || resp.status() == StatusCode::NOT_IMPLEMENTED
            {
                return Err(ApiError::NotSupported(format!("HTTP {}", resp.status())));
            }
            if !resp.status().is_success() {
                return Err(map_error_response(resp, true).await);
            }
            let etag = extract_etag(resp.headers());
            let wire: WireAnimalState = resp
                .json()
                .await
                .map_err(|e| ApiError::Validation(e.to_string()))?;
            Ok((etag, AnimalStateResponse::from(wire)))
        })?;

        // Cached without the secret: a later 304 must not look like a newly issued one.
        self.store_or_clear_animal_etag(Some(server_id.to_string()), etag_opt, &state);
        self.remember_savegame_identity(server_id, state.server_secret.as_ref().or(server_secret));
        Ok(state)
    }
}
