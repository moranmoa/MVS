//! GAP-29 re-admission (design #748), the authority part: the personal
//! invite (`for_key`, RA-5) and the owner's unban (RA-1 to RA-3). Every test
//! runs the reference `resolve` and the incremental `Resolver` over many
//! delivery orders and requires them to agree.

mod common;
mod rng;

use authority::{resolve, Action, Cut, Record, RecordId, Resolver, Role, State, PERSONAL_INVITE_MAX_MS};
use common::{actor, founded, genesis, key, rec, rec_ts, server};
use records::{Draft, Kind, PublicKey, Scope};
use rng::{SliceRandom, StdRng};

const ORDERS: u64 = 200;
const HOUR: u64 = 60 * 60 * 1000;
/// The personal invites' own `ts`.
const T0: u64 = 1_000_000_000;

fn all_orders(records: &[Record]) -> State {
    let expected = resolve(server(), records);
    let mut rng = StdRng::seed_from_u64(29);
    let mut arriving = records.to_vec();
    for round in 0..=ORDERS {
        if round > 0 {
            arriving.shuffle(&mut rng);
        }
        assert_eq!(resolve(server(), &arriving), expected, "resolve depends on order");
        let mut resolver = Resolver::new(server());
        for record in &arriving {
            resolver.insert(record.clone());
        }
        assert_eq!(resolver.state(), &expected, "incremental disagrees with resolve");
    }
    expected
}

/// A personal invite by `author` for actor `for_key`, signed at [`T0`].
fn personal(author: u8, seq: u64, deps: Vec<RecordId>, expires_ms: u64, max_uses: u32, for_key: u8) -> Record {
    let action = Action::Invite { expires_ms, max_uses, for_key: Some(actor(for_key)) };
    rec_ts(author, seq, deps, T0, action)
}

/// The usual personal invite: single-use, 24 h.
fn personal_24h(author: u8, seq: u64, deps: Vec<RecordId>, for_key: u8) -> Record {
    personal(author, seq, deps, T0 + 24 * HOUR, 1, for_key)
}

fn join_at(author: u8, seq: u64, deps: Vec<RecordId>, ts: u64, invite: &Record) -> Record {
    let mut deps = deps;
    deps.push(invite.id());
    rec_ts(author, seq, deps, ts, Action::Join { invite: invite.id() })
}

fn join(author: u8, seq: u64, deps: Vec<RecordId>, invite: &Record) -> Record {
    join_at(author, seq, deps, T0 + 1, invite)
}

fn raw_invite(body: Vec<u8>) -> Record {
    Draft {
        server: server(),
        scope: Scope::Control,
        seq: 9,
        deps: vec![genesis().id()],
        auth_deps: vec![],
        ts: T0,
        kind: Kind::Invite,
        body,
    }
    .sign(&key(0))
    .unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// KAT: the open invite keeps its 12-byte body (so its record ID is what it
/// was before `for_key`); a personal one appends the 32-byte key, with no
/// presence byte. Decoding is by length: 12 or 44, nothing else.
#[test]
fn the_invite_body_is_pinned() {
    let open = Action::Invite { expires_ms: 0x0102_0304_0506_0708, max_uses: 0x0a0b_0c0d, for_key: None };
    assert_eq!(hex(&open.body()), "08070605040302010d0c0b0a");
    let for_key = Some(PublicKey::from_bytes([0x33; 32]));
    let personal = Action::Invite { expires_ms: 0x0102_0304_0506_0708, max_uses: 1, for_key };
    assert_eq!(
        hex(&personal.body()),
        format!("080706050403020101000000{}", "33".repeat(32)),
    );

    for (len, parsed) in [(12, Some(false)), (44, Some(true))] {
        let action = Action::from_record(&raw_invite(vec![0x07; len]));
        let Some(Action::Invite { for_key, .. }) = action else { panic!("{len} bytes refused") };
        assert_eq!(Some(for_key.is_some()), parsed, "{len} bytes");
    }
    for len in [0, 8, 11, 13, 20, 43, 45, 76] {
        assert_eq!(Action::from_record(&raw_invite(vec![0x07; len])), None, "{len} bytes parsed");
    }
    let round = raw_invite(personal.body());
    assert_eq!(Action::from_record(&round), Some(personal));
}

/// RA-5: a personal invite is accepted only single-use and expiring after
/// its `ts`, at most 72 h after. Any moderator and up may sign one.
#[test]
fn a_personal_invite_is_single_use_and_short_lived() {
    let (mut records, heads) = founded(&[2, 3]);
    let moderator = rec(0, 2, heads.clone(), Action::Grant { target: actor(2), role: Role::Moderator });
    let deps = vec![moderator.id()];
    records.push(moderator);
    let ok = [
        personal_24h(0, 3, deps.clone(), 1),
        personal(0, 4, deps.clone(), T0 + PERSONAL_INVITE_MAX_MS, 1, 1),
        personal(0, 5, deps.clone(), T0 + 1, 1, 1),
        personal_24h(2, 1, deps.clone(), 1),
    ];
    let refused = [
        personal(0, 6, deps.clone(), T0 + PERSONAL_INVITE_MAX_MS + 1, 1, 1),
        personal(0, 7, deps.clone(), 0, 1, 1),
        personal(0, 8, deps.clone(), T0, 1, 1),
        personal(0, 9, deps.clone(), T0 - 1, 1, 1),
        personal(0, 10, deps.clone(), T0 + HOUR, 0, 1),
        personal(0, 11, deps.clone(), T0 + HOUR, 2, 1),
        // A plain member signs no invite, personal or not.
        personal_24h(3, 1, deps.clone(), 1),
    ];
    records.extend(ok.iter().cloned());
    records.extend(refused.iter().cloned());
    let state = all_orders(&records);
    for invite in &ok {
        assert!(state.accepted.contains(&invite.id()));
        assert_eq!(state.invites[&invite.id()].for_key, Some(actor(1)));
    }
    for invite in &refused {
        assert!(!state.accepted.contains(&invite.id()), "{:?}", Action::from_record(invite));
        assert!(!state.invites.contains_key(&invite.id()));
    }
}

/// RA-5: only the named key joins. Another key's join is refused and uses
/// nothing, also when it races the named key's join, so a leaked link
/// admits nobody else and can't be burnt.
#[test]
fn only_the_named_key_joins_through_a_personal_invite() {
    let g = genesis();
    let link = personal_24h(0, 1, vec![g.id()], 1);
    let thief = join(3, 0, vec![], &link);
    let records = vec![g.clone(), link.clone(), thief.clone()];
    let state = all_orders(&records);
    assert!(!state.accepted.contains(&thief.id()));
    assert!(!state.is_member(actor(3)));
    assert_eq!(state.invites[&link.id()].uses, 0, "a refused join uses nothing");

    // The named key races the thief, then joins after seeing it: both
    // accepted, the use counted once.
    for k_deps in [vec![], vec![thief.id()]] {
        let mine = join(1, 0, k_deps, &link);
        let state = all_orders(&[records.clone(), vec![mine.clone()]].concat());
        assert!(state.accepted.contains(&mine.id()) && state.is_member(actor(1)));
        assert!(!state.accepted.contains(&thief.id()) && !state.is_member(actor(3)));
        assert_eq!(state.invites[&link.id()].uses, 1);
    }
}

/// RA-5: single-use. After the named key left, the same link doesn't let it
/// back in.
#[test]
fn a_personal_invite_admits_once() {
    let g = genesis();
    let link = personal_24h(0, 1, vec![g.id()], 1);
    let first = join(1, 0, vec![], &link);
    let leave = rec(1, 1, vec![first.id()], Action::Leave { cut: Cut::default() });
    let again = join(1, 2, vec![leave.id()], &link);
    let state = all_orders(&[g, link.clone(), first.clone(), leave.clone(), again.clone()]);
    assert!(state.accepted.contains(&first.id()) && state.accepted.contains(&leave.id()));
    assert!(!state.accepted.contains(&again.id()));
    assert!(!state.is_member(actor(1)));
    assert_eq!(state.invites[&link.id()].uses, 1);
}

/// An expired personal invite admits nobody, its key included.
#[test]
fn an_expired_personal_invite_admits_nobody() {
    let g = genesis();
    let link = personal_24h(0, 1, vec![g.id()], 1);
    let late = join_at(1, 0, vec![], T0 + 24 * HOUR + 1, &link);
    let state = all_orders(&[g.clone(), link.clone(), late.clone()]);
    assert!(!state.accepted.contains(&late.id()) && !state.is_member(actor(1)));
    assert_eq!(state.invites[&link.id()].uses, 0);

    let in_time = join_at(1, 0, vec![], T0 + 24 * HOUR, &link);
    let state = all_orders(&[g, link, in_time.clone()]);
    assert!(state.accepted.contains(&in_time.id()));
}

/// RA-1 and RA-2: while the kick stands, no invite gets the key in, an
/// admin's personal one included, and only the owner's unban lifts it. The
/// unban doesn't make the key a member; its join through the same personal
/// invite (unused by the refused try) does.
#[test]
fn only_the_owners_unban_lets_a_kicked_key_use_its_personal_invite() {
    let (mut records, heads) = founded(&[1, 2]);
    let admin = rec(0, 2, heads, Action::Grant { target: actor(2), role: Role::Admin });
    let kick = rec(0, 3, vec![admin.id()], Action::kick(actor(1)));
    let link = personal_24h(2, 1, vec![kick.id()], 1);
    let refused = join(1, 1, vec![kick.id()], &link);
    let by_admin = rec(2, 2, vec![link.id()], Action::Unban { target: actor(1) });
    records.extend([admin, kick.clone(), link.clone(), refused.clone(), by_admin.clone()]);
    let state = all_orders(&records);
    assert!(state.accepted.contains(&link.id()));
    assert!(!state.accepted.contains(&refused.id()) && !state.accepted.contains(&by_admin.id()));
    assert!(state.kicked.contains(&actor(1)) && !state.is_member(actor(1)));
    assert_eq!(state.invites[&link.id()].uses, 0);

    let unban = rec(0, 4, vec![kick.id()], Action::Unban { target: actor(1) });
    records.push(unban.clone());
    let state = all_orders(&records);
    assert!(state.accepted.contains(&unban.id()) && !state.kicked.contains(&actor(1)));
    assert!(!state.is_member(actor(1)), "RA-2: an unban doesn't make them a member");
    assert!(state.secret_rotations.is_empty(), "RA-2: an unban rotates nothing");

    let back = join(1, 2, vec![unban.id(), refused.id()], &link);
    records.push(back.clone());
    let state = all_orders(&records);
    assert!(state.accepted.contains(&back.id()) && state.is_member(actor(1)));
    assert_eq!(state.invites[&link.id()].uses, 1);
}

/// RA-3: a moderator who hasn't seen the key's rejoin kicks it again after
/// the unban. The kick voids the concurrent join, in every order.
#[test]
fn a_kick_after_the_unban_wins_over_a_concurrent_rejoin() {
    let (mut records, heads) = founded(&[1, 2]);
    let moderator = rec(0, 2, heads, Action::Grant { target: actor(2), role: Role::Moderator });
    let kick = rec(0, 3, vec![moderator.id()], Action::kick(actor(1)));
    let unban = rec(0, 4, vec![kick.id()], Action::Unban { target: actor(1) });
    let link = personal_24h(0, 5, vec![unban.id()], 1);
    let rejoin = join(1, 1, vec![], &link);
    let again = rec(2, 1, vec![unban.id()], Action::kick(actor(1)));
    records.extend([moderator, kick, unban.clone(), link.clone(), rejoin.clone(), again.clone()]);
    let state = all_orders(&records);
    assert!(state.accepted.contains(&unban.id()) && state.accepted.contains(&again.id()));
    assert!(!state.accepted.contains(&rejoin.id()));
    assert!(state.kicked.contains(&actor(1)) && !state.is_member(actor(1)));
}

/// RA-3: an unban concurrent with a second kick (two moderators kicked the
/// key at once; the owner unbanned having seen one). The linear order
/// settles it the same way on every node and in every delivery order. The
/// unban lifts only the kick it saw: when the other kick wins, the key stays
/// kicked and its join is refused; a join that isn't after every accepted
/// kick never makes it a member.
#[test]
fn an_unban_racing_a_kick_settles_the_same_in_every_order() {
    let mut outcomes = std::collections::BTreeSet::new();
    for variant in 0..64 {
        let (mut records, heads) = founded(&[1, 2, 3]);
        let mod2 = rec(0, 2, heads, Action::Grant { target: actor(2), role: Role::Moderator });
        let mod3 = rec(0, 3, vec![mod2.id()], Action::Grant { target: actor(3), role: Role::Moderator });
        // Each of the three gets its own run of IDs.
        let kick_a = rec_ts(2, 1, vec![mod3.id()], variant % 4, Action::kick(actor(1)));
        let kick_b = rec_ts(3, 1, vec![mod3.id()], variant / 4 % 4, Action::kick(actor(1)));
        let unban = rec_ts(0, 4, vec![kick_a.id()], variant / 16, Action::Unban { target: actor(1) });
        let link = personal_24h(0, 5, vec![unban.id()], 1);
        let rejoin = join(1, 1, vec![], &link);
        records.extend([mod2, mod3, kick_a, kick_b.clone(), unban.clone(), link, rejoin.clone()]);
        let state = all_orders(&records);
        let kicked = state.kicked.contains(&actor(1));
        let joined = state.accepted.contains(&rejoin.id());
        assert_eq!(joined, state.is_member(actor(1)));
        if kicked {
            assert!(!joined, "variant {variant}: the kick won, the join must be refused");
        }
        // The join is concurrent with `kick_b`, which voids it whenever it
        // is accepted.
        if state.accepted.contains(&kick_b.id()) {
            assert!(!joined, "variant {variant}");
        }
        outcomes.insert((kicked, state.accepted.contains(&unban.id())));
    }
    assert!(outcomes.contains(&(true, true)) || outcomes.contains(&(true, false)), "{outcomes:?}");
    assert!(outcomes.contains(&(false, true)), "{outcomes:?}");
}

/// RA-3: a join the key signed while kicked, concurrent with the owner's
/// unban, never counts, whichever of the two comes first in linear order
/// (the variants move the record IDs around). The unban voids it, like a
/// kick voids the key's records it hadn't seen.
#[test]
fn a_join_signed_while_kicked_never_counts_after_a_concurrent_unban() {
    let mut first = std::collections::BTreeSet::new();
    for variant in 0..12 {
        let (mut records, heads) = founded(&[1]);
        let kick = rec(0, 2, heads, Action::kick(actor(1)));
        let link = rec(0, 3, vec![kick.id()], Action::Invite { expires_ms: 0, max_uses: 0, for_key: None });
        let early = join_at(1, 1, vec![kick.id()], variant, &link);
        let unban = rec(0, 4, vec![link.id()], Action::Unban { target: actor(1) });
        records.extend([kick, link.clone(), early.clone(), unban.clone()]);
        let state = all_orders(&records);
        assert!(state.accepted.contains(&unban.id()), "variant {variant}");
        assert!(!state.accepted.contains(&early.id()), "variant {variant}: a join signed while kicked counted");
        assert!(!state.is_member(actor(1)));
        first.insert(unban.id() < early.id());

        // A join after the unban, through the same link, does count.
        let after = join(1, 2, vec![unban.id(), early.id()], &link);
        records.push(after.clone());
        let state = all_orders(&records);
        assert!(state.accepted.contains(&after.id()) && state.is_member(actor(1)), "variant {variant}");
    }
    assert_eq!(first.len(), 2, "both ID orders covered");
}

/// RA-3 (SL on #750): an unban counts only for a kick it saw. A stale owner
/// device's unban, concurrent with the kick, is refused in every order, and
/// voids nothing: the kicked moderator's post, its invite and the join
/// through it, all seen by the kick, stand.
#[test]
fn an_unban_concurrent_with_the_kick_is_refused_and_voids_nothing() {
    let mut orders = std::collections::BTreeSet::new();
    // `saw_all`: the stale unban saw everything but the kick, so the two
    // race on ID; otherwise it saw only the grant (K's records are
    // concurrent with it).
    for (variant, saw_all) in (0..48).map(|v| (v, v % 2 == 0)) {
        let (mut records, heads) = founded(&[1]);
        let moderator = rec(0, 2, heads, Action::Grant { target: actor(1), role: Role::Moderator });
        let post = rec(1, 1, vec![moderator.id()], Action::Post { text: "before".into() });
        let link = rec(1, 2, vec![post.id()], Action::Invite { expires_ms: 0, max_uses: 0, for_key: None });
        let guest = join(5, 0, vec![], &link);
        let kick = rec(0, 3, vec![guest.id()], Action::kick(actor(1)));
        let seen = if saw_all { guest.id() } else { moderator.id() };
        let stale = rec_ts(0, 3, vec![seen], variant + 1, Action::Unban { target: actor(1) });
        records.extend([moderator, post.clone(), link.clone(), guest.clone(), kick.clone(), stale.clone()]);
        let state = all_orders(&records);
        assert!(!state.accepted.contains(&stale.id()), "variant {variant}: an unban that never saw the kick");
        assert!(state.kicked.contains(&actor(1)) && state.removed[&actor(1)] == kick.id());
        for kept in [&post, &link, &guest] {
            assert!(state.accepted.contains(&kept.id()), "variant {variant}");
        }
        assert!(state.is_member(actor(5)));
        if saw_all {
            orders.insert(stale.id() < kick.id());
        }
    }
    assert_eq!(orders.len(), 2, "both ID orders covered");
}

/// RA-3 (SL on #750), two owner devices: the owner unbans on one device, the
/// key rejoins and posts, and is kicked again; a second, stale device then
/// unbans the first kick too. In every order and either ID order of the two
/// unbans: the second kick stands, and the rejoin and the post between it
/// and the rejoin stay accepted. A sibling unban spares records that
/// descend from the other.
#[test]
fn a_stale_second_unban_never_undoes_a_rekick_or_wipes_the_rejoin() {
    let mut orders = std::collections::BTreeSet::new();
    for variant in 0..12 {
        let (mut records, heads) = founded(&[1]);
        let kick1 = rec(0, 2, heads, Action::kick(actor(1)));
        let unban1 = rec(0, 3, vec![kick1.id()], Action::Unban { target: actor(1) });
        let link = personal_24h(0, 4, vec![unban1.id()], 1);
        let rejoin = join(1, 1, vec![], &link);
        let post = rec(1, 2, vec![rejoin.id()], Action::Post { text: "back".into() });
        let kick2 = rec(0, 5, vec![post.id()], Action::kick(actor(1)));
        let unban2 = rec_ts(0, 3, vec![kick1.id()], variant + 1, Action::Unban { target: actor(1) });
        records.extend([kick1, unban1.clone(), link, rejoin.clone(), post.clone(), kick2.clone(), unban2.clone()]);
        let state = all_orders(&records);
        assert!(state.kicked.contains(&actor(1)), "variant {variant}: the re-kick was undone");
        assert_eq!(state.removed[&actor(1)], kick2.id(), "variant {variant}");
        assert!(state.accepted.contains(&kick2.id()), "variant {variant}");
        assert!(state.accepted.contains(&rejoin.id()), "variant {variant}: the rejoin was wiped");
        assert!(state.accepted.contains(&post.id()), "variant {variant}: the post was wiped");
        // Exactly one of the two unbans lifted the first kick.
        let unbans = [&unban1, &unban2].iter().filter(|u| state.accepted.contains(&u.id())).count();
        assert_eq!(unbans, 1, "variant {variant}");
        orders.insert(unban2.id() < unban1.id());
    }
    assert_eq!(orders.len(), 2, "both ID orders covered");
}

/// RA-3 (SL nit on #750): a sibling spares only if it saw the kick this
/// unban lifts. A stale owner unban of an older kick doesn't make a join the
/// key signed during a later kick count, in either ID order.
#[test]
fn an_older_stale_unban_never_spares_a_join_signed_during_a_later_kick() {
    let mut orders = std::collections::BTreeSet::new();
    for variant in 0..24 {
        let (mut records, heads) = founded(&[1]);
        let open = |seq, deps| rec(0, seq, deps, Action::Invite { expires_ms: 0, max_uses: 0, for_key: None });
        let kick0 = rec(0, 2, heads, Action::kick(actor(1)));
        let unban_a = rec(0, 3, vec![kick0.id()], Action::Unban { target: actor(1) });
        // A second owner device, stale: it never sees anything after kick0.
        let unban_b = rec_ts(0, 3, vec![kick0.id()], 1, Action::Unban { target: actor(1) });
        let link0 = open(4, vec![unban_a.id()]);
        let rejoin = join(1, 1, vec![], &link0);
        let kick1 = rec(0, 5, vec![rejoin.id()], Action::kick(actor(1)));
        let link1 = open(6, vec![kick1.id()]);
        // Signed while kicked by kick1, on top of the stale unban.
        let early = join_at(1, 2, vec![rejoin.id(), unban_b.id()], T0 + 2 + variant, &link1);
        let unban1 = rec_ts(0, 7, vec![link1.id()], variant, Action::Unban { target: actor(1) });
        records.extend([kick0, unban_a, unban_b, link0, rejoin.clone(), kick1, link1, early.clone(), unban1.clone()]);
        let state = all_orders(&records);
        assert!(state.accepted.contains(&rejoin.id()), "variant {variant}");
        assert!(state.accepted.contains(&unban1.id()), "variant {variant}");
        assert!(!state.accepted.contains(&early.id()), "variant {variant}: a join signed while kicked counted");
        assert!(!state.is_member(actor(1)), "variant {variant}");
        orders.insert(early.id() < unban1.id());
    }
    assert_eq!(orders.len(), 2, "both ID orders covered");
}
