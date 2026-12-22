//! Property-based tests for untrusted external parsers in `marquee-integrations`.
//!
//! Verifies that bencode `.torrent` infohash extraction, magnet URI parsing, and
//! Torznab/Newznab XML parsers never panic on arbitrary bytes or strings and always
//! return valid normalized hex infohashes when `Some`.

use marquee_domain::IndexerProtocol;
use marquee_integrations::downloads::{extract_magnet_infohash, extract_torrent_infohash};
use marquee_integrations::{parse_caps_xml, parse_rss_xml};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn extract_torrent_infohash_never_panics_and_emits_valid_hex(bytes in prop::collection::vec(any::<u8>(), 0..2048)) {
        if let Some(hash) = extract_torrent_infohash(&bytes) {
            prop_assert!(hash.len() == 40 || hash.len() == 64, "unexpected hash len: {}", hash.len());
            prop_assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()), "non-hex hash: {hash}");
        }
    }

    #[test]
    fn extract_magnet_infohash_never_panics_and_emits_valid_hex(input in ".*") {
        if let Some(hash) = extract_magnet_infohash(&input) {
            prop_assert!(hash.len() == 40 || hash.len() == 64, "unexpected hash len: {}", hash.len());
            prop_assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()), "non-hex hash: {hash}");
        }
    }

    #[test]
    fn torznab_and_newznab_xml_parsers_never_panic_on_arbitrary_input(xml in ".*") {
        let _ = parse_caps_xml(&xml);
        let _ = parse_rss_xml(&xml, IndexerProtocol::Torznab);
        let _ = parse_rss_xml(&xml, IndexerProtocol::Newznab);
    }
}
