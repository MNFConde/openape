use super::*;

#[test]
fn summary_reserves_first_page_header_and_full_following_pages() {
    for (tracks, pages) in [(0, 1), (17, 1), (18, 2), (37, 2), (38, 3), (57, 3), (58, 4)] {
        assert_eq!(summary_page_count(tracks), pages, "{tracks} tracks");
    }
}
