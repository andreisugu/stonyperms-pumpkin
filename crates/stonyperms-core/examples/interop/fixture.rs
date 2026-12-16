//! The interop fixture data set, shared by `examples/interop_export.rs` and
//! `examples/interop_sqlite.rs`.
//!
//! Both programs seed exactly these records, so the export bundle and the SQLite database
//! carry one data set and `scripts/interop-check.sh` asserts a single expected set against
//! both. The records are chosen to cover what a lossy conversion breaks first: a group weight
//! and display name, a permission node, a static metadata key, a prioritized metadata entry
//! with a `world` context, a prioritized prefix, a parent relationship, an ordered track, and
//! a user whose primary group is the group above.
//!
//! This module is pulled in with `#[path = "interop/fixture.rs"]` instead of being compiled
//! as an example of its own: cargo only treats `examples/*.rs` and `examples/*/main.rs` as
//! examples, so a directory holding just this file is never built alone.

use std::collections::BTreeMap;

use stonyperms_core::Result;
use stonyperms_core::local::model::{Affix, Group, Inheritance, MetaEntry, Node, Track, User};
use stonyperms_core::local::storage::LocalStorage;
use uuid::Uuid;

/// UUID of the fixture user, spelled out so the shell assertions can name it.
pub const USER_ID: Uuid = Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_00a1);

/// Name of the group the fixture user belongs to.
pub const USER_GROUP: &str = "interop";

/// Seeds the fixture data set into any store, in groups, tracks, users order.
pub fn seed<S: LocalStorage>(storage: &S) -> Result<()> {
    for group in groups() {
        storage.save_group(&group)?;
    }
    for track in tracks() {
        storage.save_track(&track)?;
    }
    for user in users() {
        storage.save_user(&user)?;
    }
    Ok(())
}

/// The two fixture groups: the user's group, and a heavier child that inherits from it.
fn groups() -> Vec<Group> {
    let mut member = Group::new(USER_GROUP, 40);
    member.display_name = "Interop Team".to_owned();
    member.nodes = vec![Node {
        key: "interop.command.use".to_owned(),
        value: true,
        ..Node::default()
    }];
    member.meta = BTreeMap::from([("interop.rank".to_owned(), "gold".to_owned())]);
    member.meta_entries = vec![MetaEntry {
        key: "interop.tier".to_owned(),
        value: "gold".to_owned(),
        priority: 7,
        contexts: BTreeMap::from([("world".to_owned(), "lobby".to_owned())]),
        ..MetaEntry::default()
    }];
    member.prefixes = vec![Affix {
        priority: 50,
        value: "&6[Interop&r]".to_owned(),
        ..Affix::default()
    }];

    let mut vip = Group::new("interop-vip", 90);
    vip.display_name = "Interop VIP".to_owned();
    vip.parents = vec![Inheritance {
        group: USER_GROUP.to_owned(),
        ..Inheritance::default()
    }];
    vip.nodes = vec![Node {
        key: "interop.admin".to_owned(),
        value: true,
        ..Node::default()
    }];

    vec![member, vip]
}

/// One track, with the two groups in a fixed order so position preservation is asserted.
fn tracks() -> Vec<Track> {
    let mut track = Track::new("interop-track");
    track.groups = vec![USER_GROUP.to_owned(), "interop-vip".to_owned()];
    vec![track]
}

/// One user, primary group set to the fixture group.
fn users() -> Vec<User> {
    let mut user = User::new(USER_ID, "InteropPlayer");
    user.primary_group = USER_GROUP.to_owned();
    vec![user]
}
