mod service;
mod types;

pub use types::{AddWatchlistItemInput, WatchlistItemView};

use marquee_db::DbPools;

use crate::events::EventBus;
use crate::settings::SettingsService;

#[derive(Clone)]
pub struct WatchlistService {
    pub(super) db: DbPools,
    pub(super) settings: SettingsService,
    pub(super) events: EventBus,
}

impl WatchlistService {
    pub fn new(db: DbPools, settings: SettingsService, events: EventBus) -> Self {
        Self {
            db,
            settings,
            events,
        }
    }
}
