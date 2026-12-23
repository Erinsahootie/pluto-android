//! Regression for the 2026-12-22 black canvas: on Android
//! `load_system_fonts` used to load nothing, so cosmic-text
//! shaping panicked "no default font found". The Android
//! branch now also registers this bundled Sightline face and
//! maps generic families onto it when no system face matches.
//! The branch itself is cfg(android); this host test proves
//! the bundled bytes parse and answer a generic query.
use fontdb::{Database, Family, Query, SIGHTLINE_TTF};

#[test]
fn bundled_sightline_answers_generic_sans_query() {
    assert_eq!(SIGHTLINE_TTF.len(), 20048);
    let mut db = Database::new();
    db.load_font_data(SIGHTLINE_TTF.to_vec());
    assert_eq!(db.len(), 1);
    db.set_sans_serif_family("Sightline");
    let id = db
        .query(&Query {
            families: &[Family::SansSerif],
            ..Query::default()
        })
        .expect("generic sans-serif must resolve to bundled face");
    let face = db.face(id).expect("queried face exists");
    assert!(face.families.iter().any(|(n, _)| n == "Sightline"));
}
