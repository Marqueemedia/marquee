//! Bounded offset pagination request/response types shared across DB queries and API DTOs.
//!
//! Owns `PageRequest`, `NormalizedPage`, and `Paginated<T>` with saturating offset arithmetic
//! and OpenAPI (`utoipa`) schema derives. Does *not* execute SQL queries (`marquee-core`) or
//! handle Arr v3 wire pagination (`marquee-arr-v3`).
//! Invariants: clamps `page` to `1..=10_000`, `page_size` to `1..=200`, and caps `has_more` at `MAX_PAGE_NUMBER`.

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

#[derive(Debug, Clone, Copy, Default, Deserialize, IntoParams)]
pub struct PageRequest {
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

const MAX_PAGE_NUMBER: u64 = 10_000;

impl PageRequest {
    pub fn normalized(self) -> NormalizedPage {
        let page = self.page.unwrap_or(1).clamp(1, MAX_PAGE_NUMBER);
        let page_size = self.page_size.unwrap_or(50).clamp(1, 200);
        let offset = (page - 1)
            .saturating_mul(page_size)
            .min(i64::MAX as u64);
        NormalizedPage {
            page,
            page_size,
            offset,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NormalizedPage {
    pub page: u64,
    pub page_size: u64,
    pub offset: u64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Paginated<T> {
    pub items: Vec<T>,
    pub page: u64,
    pub page_size: u64,
    pub total: u64,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

impl<T> Paginated<T> {
    pub fn new(items: Vec<T>, norm: NormalizedPage, total: u64) -> Self {
        let has_more =
            norm.page < MAX_PAGE_NUMBER && norm.offset.saturating_add(norm.page_size) < total;
        Self {
            items,
            page: norm.page,
            page_size: norm.page_size,
            total,
            has_more,
            next_cursor: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_PAGE_NUMBER, PageRequest, Paginated};

    #[test]
    fn normalized_clamps_bounds_and_defaults() {
        let def = PageRequest::default().normalized();
        assert_eq!(def.page, 1);
        assert_eq!(def.page_size, 50);
        assert_eq!(def.offset, 0);

        let low = PageRequest {
            page: Some(0),
            page_size: Some(0),
        }
        .normalized();
        assert_eq!(low.page, 1);
        assert_eq!(low.page_size, 1);
        assert_eq!(low.offset, 0);

        let high = PageRequest {
            page: Some(u64::MAX),
            page_size: Some(99_999),
        }
        .normalized();
        assert_eq!(high.page, MAX_PAGE_NUMBER);
        assert_eq!(high.page_size, 200);
        assert_eq!(high.offset, (MAX_PAGE_NUMBER - 1) * 200);
    }

    #[test]
    fn has_more_stops_at_max_page_number() {
        let last_norm = PageRequest {
            page: Some(MAX_PAGE_NUMBER),
            page_size: Some(50),
        }
        .normalized();
        let page: Paginated<u32> = Paginated::new(vec![1], last_norm, u64::MAX);
        assert!(!page.has_more);

        let prev_norm = PageRequest {
            page: Some(MAX_PAGE_NUMBER - 1),
            page_size: Some(50),
        }
        .normalized();
        let prev_page: Paginated<u32> = Paginated::new(vec![1], prev_norm, u64::MAX);
        assert!(prev_page.has_more);

        let exact_norm = PageRequest {
            page: Some(2),
            page_size: Some(10),
        }
        .normalized();
        let exact_page: Paginated<u32> = Paginated::new(vec![], exact_norm, 20);
        assert!(!exact_page.has_more);
    }
}
