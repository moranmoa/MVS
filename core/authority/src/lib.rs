//! Deterministic resolution of a server's control log.
//!
//! Every peer runs [`resolve`] on the set of control records it holds. The
//! result depends only on that set, never on the order records arrived in, so
//! peers holding the same records always agree on the server state.
//! [`Resolver`] reaches the same result incrementally, one arriving record at a
//! time; `resolve` stays the reference it is tested against.
//!
//! Channel records are judged against the resolved control log by
//! [`check_channel`] (see the `channel` module).
//!
//! Rules:
//! - The genesis author is the owner and can't be demoted or kicked.
//! - Only the genesis of the record's own server counts: the server ID is
//!   derived from the owner's key (see `records::ServerId::derive`), and
//!   records of any other server are ignored.
//! - Rank: owner > admin > moderator > member. An actor can only grant a role
//!   below its own, and only revoke or kick someone ranked below it. Grants
//!   only promote; demoting is a revoke. A kicked actor can't be kicked again.
//! - Membership: the owner is a member; anyone else becomes one by a `Join`
//!   that names an invite and depends on it. Moderators and above sign
//!   invites. A join is accepted while the invite is unrevoked, has uses left
//!   (counted in linear order), hasn't expired and its author isn't kicked.
//!   A personal invite (`for_key`, GAP-29 RA-5) admits only that key: a
//!   join by any other key is refused and uses nothing. It is accepted only
//!   single-use and expiring within 72 h of its `ts`.
//!   A kick ends membership and blocks rejoining. Posts and grants need a
//!   member. An invite is revoked by its author or by someone ranked above
//!   them, and the revoke voids every join through it that isn't one of its
//!   causal ancestors: a join racing a revoke loses, whatever the linear
//!   order, and the joiner needs a new invite. A revoke or kick of the
//!   invite's author does the same for all their invites, so a demoted or
//!   kicked moderator's links stop working even for joins that only depend
//!   on the invite.
//! - A revoke voids the target's privileged actions that are concurrent with
//!   it (neither causal ancestors nor descendants of it). A kick voids all of
//!   the target's concurrent records. This blocks "backdating": signing new
//!   records whose deps point at state from before the removal. A record
//!   that descends from the removal was signed knowing it and is judged by
//!   the state there, so a re-granted moderator acts again, and a key the
//!   owner unbanned can join again.
//! - Only the owner unbans a kicked key. It doesn't make them a member: they
//!   join again through an invite, by a join that descends from the unban.
//!   GAP-29 RA-3: an unban counts only for a kick it saw (the key's current
//!   kick is one of its ancestors), and it voids the key's records
//!   concurrent with it, so a join signed while kicked never counts,
//!   whatever the linear order. It spares the key's records that descend
//!   from a sibling: another owner unban of the key that isn't one of its
//!   ancestors (a second owner device undoing the same kick). When two kicks of the same
//!   target are concurrent, only the first in linear order is accepted (the
//!   target is already kicked by the second), so only its voids apply.
//! - Channels: only the owner creates, renames and deletes them (ש-10),
//!   each channel ID once; the latest edit counts, and a deleted ID isn't
//!   reused. A new server's first channel, #general, is created with its
//!   genesis ([`sign_new_server`]) and can't be deleted (ש-20).
//! - Age: a member claims their own age, 18+ or not, and the latest claim in
//!   linear order counts. The birth date never leaves the device (B7).
//! - Server lifecycle: the owner or an admin renames the server
//!   (`ServerEdit`, strict name rule); the latest rename in linear order
//!   names it. A member other than the owner leaves (`Leave`): their role and
//!   membership end, a rejoin starts as a member, and a kicked key can't
//!   leave, so a ban survives. The owner deletes the server (`ServerClose`):
//!   the first close in linear order with the genesis in its past wins, and
//!   only that close's causal past stays accepted; everything concurrent
//!   with it or after it is refused, on every arrival order.
//! - Ties between concurrent records are broken by the record ID.
//!
//! Records come from the `records` crate, so they are signed and their IDs are
//! content hashes. Records outside the control-log scope are ignored, and so
//! is a record whose body doesn't parse for its kind (it stays in the graph,
//! but is never accepted). Timestamps are informational, with one exception:
//! a join's claimed `ts` is compared with its invite's expiry. That expiry is
//! soft, an accepted risk: a joiner holding the invite can backdate `ts`.
//! Peers don't drop joins by their own clock, since peers with different
//! clocks would then disagree. The hard controls are the use limit and a
//! revoke-invite, which the client posts when an invite expires.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};

pub use records::{ChannelId, PublicKey, Record, RecordId, ServerId, Stub};
use records::{Draft, Kind, RecordError, Scope, SigningKey, GENESIS_NONCE_LEN, MAX_CUT_ENTRIES};

mod channel;
pub mod image;
mod incremental;
pub use channel::{
    check_channel, check_channel_with, check_stub, message_text_ok, privileged_only, witness,
    ChannelGraph, Context, Entry, Refusal, Removal, Verdict, Void, VoidRule,
    MAX_MESSAGE_CODE_POINTS, MAX_WITNESS_DEPTH,
};
pub use incremental::{Inserted, Resolver, Stats, MAX_PENDING};

/// An actor is identified by their Ed25519 public key.
pub type Actor = PublicKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Member,
    Moderator,
    Admin,
    Owner,
}

impl Role {
    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(code: u8) -> Option<Role> {
        [Role::Member, Role::Moderator, Role::Admin, Role::Owner].get(usize::from(code)).copied()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Genesis,
    Grant {
        target: Actor,
        role: Role,
    },
    Revoke {
        target: Actor,
        cut: Cut,
    },
    Kick {
        target: Actor,
        cut: Cut,
    },
    Post {
        text: String,
    },
    /// `expires_ms`: last join `ts` accepted, 0 for never. `max_uses`: 0 for
    /// unlimited. `for_key` (GAP-29 RA-5): a personal invite, which admits
    /// only that key. It must be single-use and expire within
    /// [`PERSONAL_INVITE_MAX_MS`] of the invite's `ts`.
    Invite {
        expires_ms: u64,
        max_uses: u32,
        for_key: Option<Actor>,
    },
    /// The record must also list `invite` in its deps.
    RevokeInvite {
        invite: RecordId,
    },
    /// The record must also list `invite` in its deps.
    Join {
        invite: RecordId,
    },
    /// The author's own age claim: 18+ or not (B7). Only the claim, never a
    /// birth date: that stays on the author's device.
    AgeClaim {
        adult: bool,
    },
    /// The owner creates a channel. Body: the channel ID, `history u8`
    /// (reserved for D30, must be 0), flags (bit 0: 18+, the rest 0), then
    /// the name, 1 to [`MAX_CHANNEL_NAME`] code points. The server's first
    /// channel in linear order is its #general.
    ChannelCreate {
        channel: ChannelId,
        adult: bool,
        name: String,
    },
    /// The owner renames a channel or changes its 18+ flag. Body: as a create.
    ChannelEdit {
        channel: ChannelId,
        adult: bool,
        name: String,
    },
    /// The owner deletes a channel, never #general. Body: the channel ID.
    ChannelDelete {
        channel: ChannelId,
    },
    /// G-14: the owner or an admin sets a live channel's topic; an empty
    /// topic clears it. Body: the channel ID, `history u8`, then the topic,
    /// which follows [`channel_topic_ok`] or is empty. The history byte is
    /// frozen at 0: older peers refuse anything else, so any future use
    /// (D30) is a new wire format behind a new cap.
    ChannelTopic {
        channel: ChannelId,
        topic: String,
    },
    /// The owner lets a kicked key back: it may join again through an invite.
    /// It isn't made a member.
    Unban {
        target: Actor,
    },
    /// The owner or an admin renames the server. Body: `history u8` (0), then
    /// JSON `{"v": 1, "name": ...}`; unknown fields are ignored, so later
    /// versions can add some. The name follows [`server_name_ok`].
    ServerEdit {
        name: String,
    },
    /// G-51: the owner or an admin sets or clears the server's icon. Body:
    /// `history u8` (0), `type u8` (0 clears; 1 PNG, 2 WebP), then a still
    /// image ([`image::still_size`], at most `records::MAX_SERVER_ICON_BYTES`
    /// and [`ICON_SIDE_MAX`] px a side).
    ServerIcon {
        icon: Option<Icon>,
    },
    /// G-51: the owner or an admin sets the server's description; empty
    /// clears it. Body: `history u8` (0), then UTF-8 following
    /// [`server_description_ok`].
    ServerDescription {
        text: String,
    },
    /// T17: one part of a server secret rotation, by a moderator or above.
    /// Body: `rotation [u8; 32]`, `part u8`, `parts u8` (records checks the
    /// header), then the sealed boxes, opaque here (`groupkeys`, box label
    /// `mvs/sync-secret-box/v1`), then `replaces [u8; 32]`. Privileged, so
    /// a concurrent kick or revoke voids it; `State::secret_rotations` lists
    /// the accepted parts in linear order, and `core/api` assembles and
    /// picks the latest complete rotation.
    ///
    /// `replaces` (G-53r-2, TL): the control-log handle of the sync secret
    /// this rotation replaces, the same in every part of one rotation (a
    /// rotation whose parts disagree counts for nothing:
    /// [`State::secret_rotations`]). A joiner whose link's secret has that
    /// handle knows, from a verified record, that its link no longer works.
    /// Required: no released build wrote rotations before it.
    SecretRotation {
        rotation: RecordId,
        part: u8,
        parts: u8,
        sealed: Vec<u8>,
        replaces: [u8; 32],
    },
    /// G-52: the owner changes the server's age limit. Body: `min u8`, one
    /// of 0, 16 and 18; anything else doesn't parse. 18 only from an owner
    /// whose latest accepted age claim at the record says 18+ (PO on #512).
    /// Privileged. `State::age_limit` is the latest accepted in linear
    /// order; `State::age_raise` the latest that raised it to 18.
    ServerAgeLimit {
        min: u8,
    },
    /// A member other than the owner leaves the server. It ends their role
    /// and membership; unlike a kick, they may join again. Body: a cut.
    Leave {
        cut: Cut,
    },
    /// The owner deletes the server for good. Body: empty. Only the first
    /// close and its causal past stay accepted.
    ServerClose,
}

impl Action {
    /// A kick with an empty cut.
    pub fn kick(target: Actor) -> Action {
        Action::Kick { target, cut: Cut::default() }
    }

    /// A revoke with an empty cut.
    pub fn revoke(target: Actor) -> Action {
        Action::Revoke { target, cut: Cut::default() }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Action::Genesis => Kind::Genesis,
            Action::Grant { .. } => Kind::Grant,
            Action::Revoke { .. } => Kind::Revoke,
            Action::Kick { .. } => Kind::Kick,
            Action::Post { .. } => Kind::Post,
            Action::Invite { .. } => Kind::Invite,
            Action::RevokeInvite { .. } => Kind::RevokeInvite,
            Action::Join { .. } => Kind::Join,
            Action::AgeClaim { .. } => Kind::AgeClaim,
            Action::ChannelCreate { .. } => Kind::ChannelCreate,
            Action::ChannelEdit { .. } => Kind::ChannelEdit,
            Action::ChannelDelete { .. } => Kind::ChannelDelete,
            Action::ChannelTopic { .. } => Kind::ChannelTopic,
            Action::Unban { .. } => Kind::Unban,
            Action::ServerEdit { .. } => Kind::ServerEdit,
            Action::ServerIcon { .. } => Kind::ServerIcon,
            Action::ServerDescription { .. } => Kind::ServerDescription,
            Action::SecretRotation { .. } => Kind::SecretRotation,
            Action::ServerAgeLimit { .. } => Kind::ServerAgeLimit,
            Action::Leave { .. } => Kind::Leave,
            Action::ServerClose => Kind::ServerClose,
        }
    }

    /// Body encoding: target key (32 bytes), then the role byte for a grant
    /// or the cut for a revoke or kick;
    /// UTF-8 text for a post; `expires_ms` (u64 LE) then `max_uses` (u32 LE)
    /// for an invite; the invite's record ID for a revoke-invite or a join;
    /// the target key alone for an unban.
    /// A genesis body (nonce, then server metadata) is not read here: write
    /// one with [`sign_genesis`].
    pub fn body(&self) -> Vec<u8> {
        match self {
            Action::Genesis => Vec::new(),
            Action::Grant { target, role } => {
                let mut body = target.as_bytes().to_vec();
                body.push(role.code());
                body
            }
            Action::Revoke { target, cut } | Action::Kick { target, cut } => {
                let mut body = target.as_bytes().to_vec();
                cut.encode(&mut body);
                body
            }
            Action::Post { text } => text.as_bytes().to_vec(),
            // No presence byte: a 12-byte body is an open invite, so an
            // open invite's bytes and ID are what they were before `for_key`.
            Action::Invite { expires_ms, max_uses, for_key } => [
                &expires_ms.to_le_bytes()[..],
                &max_uses.to_le_bytes(),
                for_key.as_ref().map_or(&[][..], |key| key.as_bytes()),
            ]
            .concat(),
            Action::RevokeInvite { invite } | Action::Join { invite } => invite.as_bytes().to_vec(),
            Action::ChannelCreate { channel, adult, name }
            | Action::ChannelEdit { channel, adult, name } => {
                [channel.as_bytes().as_slice(), &[0, u8::from(*adult)], name.as_bytes()].concat()
            }
            Action::ChannelDelete { channel } => channel.as_bytes().to_vec(),
            Action::ChannelTopic { channel, topic } => {
                [channel.as_bytes().as_slice(), &[0], topic.as_bytes()].concat()
            }
            Action::AgeClaim { adult } => vec![u8::from(*adult)],
            Action::Unban { target } => target.as_bytes().to_vec(),
            Action::ServerEdit { name } => {
                let json = serde_json::json!({ "v": 1, "name": name });
                [vec![0], serde_json::to_vec(&json).expect("a JSON object")].concat()
            }
            Action::ServerIcon { icon: None } => vec![0, 0],
            Action::ServerIcon { icon: Some(icon) } => [vec![0, icon.kind.byte()], icon.bytes.clone()].concat(),
            Action::ServerDescription { text } => [vec![0], text.as_bytes().to_vec()].concat(),
            Action::SecretRotation { rotation, part, parts, sealed, replaces } => {
                [rotation.as_bytes().as_slice(), &[*part, *parts], sealed, replaces].concat()
            }
            Action::ServerAgeLimit { min } => vec![*min],
            Action::Leave { cut } => {
                let mut body = Vec::new();
                cut.encode(&mut body);
                body
            }
            Action::ServerClose => Vec::new(),
        }
    }

    /// Reads the action out of a control record; `None` if the body doesn't
    /// parse for the record's kind.
    pub fn from_record(record: &Record) -> Option<Action> {
        let body = record.body();
        let key = |bytes: &[u8]| Some(PublicKey::from_bytes(bytes.try_into().ok()?));
        let id = |bytes: &[u8]| Some(RecordId::from_bytes(bytes.try_into().ok()?));
        match record.kind() {
            Kind::Genesis => Some(Action::Genesis),
            Kind::Grant => {
                let (target, role) = body.split_at_checked(32)?;
                let [role] = role else { return None };
                // Only moderator and admin can be granted: demoting is a
                // revoke, and ownership comes from the genesis.
                let role =
                    Role::from_code(*role).filter(|r| *r > Role::Member && *r < Role::Owner)?;
                Some(Action::Grant { target: key(target)?, role })
            }
            Kind::Revoke | Kind::Kick => {
                let (target, cut) = body.split_at_checked(32)?;
                let (target, cut) = (key(target)?, Cut::parse(cut)?);
                Some(if record.kind() == Kind::Kick {
                    Action::Kick { target, cut }
                } else {
                    Action::Revoke { target, cut }
                })
            }
            Kind::Post => Some(Action::Post { text: String::from_utf8(body.to_vec()).ok()? }),
            Kind::Invite => {
                // By length: 12 bytes is open, 44 is personal, else refused.
                let (expires, rest) = body.split_at_checked(8)?;
                let (uses, for_key) = rest.split_at_checked(4)?;
                let for_key = match for_key.len() {
                    0 => None,
                    _ => Some(key(for_key)?),
                };
                Some(Action::Invite {
                    expires_ms: u64::from_le_bytes(expires.try_into().ok()?),
                    max_uses: u32::from_le_bytes(uses.try_into().ok()?),
                    for_key,
                })
            }
            Kind::RevokeInvite => Some(Action::RevokeInvite { invite: id(body)? }),
            Kind::Join => Some(Action::Join { invite: id(body)? }),
            Kind::AgeClaim => match body {
                [0] => Some(Action::AgeClaim { adult: false }),
                [1] => Some(Action::AgeClaim { adult: true }),
                _ => None,
            },
            Kind::ChannelCreate | Kind::ChannelEdit => {
                let (channel, rest) = body.split_first_chunk::<32>()?;
                let [history, flags, name @ ..] = rest else { return None };
                // No history mode is defined before D30, and only the 18+ flag.
                if *history != 0 || *flags > 1 {
                    return None;
                }
                let name = String::from_utf8(name.to_vec()).ok().filter(|n| channel_name_ok(n))?;
                let (channel, adult) = (ChannelId::from_bytes(*channel), *flags == 1);
                Some(if record.kind() == Kind::ChannelCreate {
                    Action::ChannelCreate { channel, adult, name }
                } else {
                    Action::ChannelEdit { channel, adult, name }
                })
            }
            Kind::ChannelDelete => Some(Action::ChannelDelete {
                channel: ChannelId::from_bytes(body.try_into().ok()?),
            }),
            Kind::ChannelTopic => {
                let (channel, rest) = body.split_first_chunk::<32>()?;
                let [history, topic @ ..] = rest else { return None };
                // No history mode is defined before D30.
                if *history != 0 {
                    return None;
                }
                // Already in wire form: `channel_topic` leaves it unchanged.
                let topic = String::from_utf8(topic.to_vec())
                    .ok()
                    .filter(|t| channel_topic(t).as_deref() == Some(t.as_str()))?;
                Some(Action::ChannelTopic { channel: ChannelId::from_bytes(*channel), topic })
            }
            Kind::Unban => Some(Action::Unban { target: key(body)? }),
            Kind::ServerEdit => {
                // No history mode is defined before D30.
                let (&history, json) = body.split_first()?;
                if history != 0 {
                    return None;
                }
                let edit: ServerEditBody = serde_json::from_slice(json).ok()?;
                (edit.v == 1 && server_name_ok(&edit.name))
                    .then_some(Action::ServerEdit { name: edit.name })
            }
            // G-51. No history mode is defined before D30.
            Kind::ServerIcon => {
                let [0, kind, image @ ..] = body else { return None };
                let icon = match (*kind, image.is_empty()) {
                    (0, true) => None,
                    (kind, false) => {
                        let kind = image::ImageType::from_byte(kind)?;
                        if image.len() > records::MAX_SERVER_ICON_BYTES {
                            return None;
                        }
                        image::still_size(image, kind, ICON_SIDE_MAX)?;
                        Some(Icon { kind, bytes: image.to_vec() })
                    }
                    _ => return None,
                };
                Some(Action::ServerIcon { icon })
            }
            Kind::ServerDescription => {
                let [0, text @ ..] = body else { return None };
                let text = String::from_utf8(text.to_vec())
                    .ok()
                    .filter(|t| t.is_empty() || server_description_ok(t))?;
                Some(Action::ServerDescription { text })
            }
            // T17: records already checked the header (part < parts <= 32).
            Kind::SecretRotation => {
                let (rotation, rest) = body.split_at_checked(32)?;
                let [part, parts, rest @ ..] = rest else { return None };
                let (sealed, replaces) = rest.split_at_checked(rest.len().checked_sub(32)?)?;
                Some(Action::SecretRotation {
                    rotation: id(rotation)?,
                    part: *part,
                    parts: *parts,
                    sealed: sealed.to_vec(),
                    replaces: replaces.try_into().ok()?,
                })
            }
            Kind::ServerAgeLimit => match body {
                [min @ (0 | 16 | 18)] => Some(Action::ServerAgeLimit { min: *min }),
                _ => None,
            },
            Kind::Leave => Some(Action::Leave { cut: Cut::parse(body)? }),
            Kind::ServerClose => body.is_empty().then_some(Action::ServerClose),
            // Channel kinds are judged by the channel checks (B4-4).
            Kind::Message
            | Kind::MessageEdit
            | Kind::MessageDelete
            | Kind::KeyRotation
            | Kind::Reaction => None,
        }
    }

    /// The actor whose role is changed by a grant, revoke, kick or unban.
    fn target(&self) -> Option<Actor> {
        match self {
            Action::Grant { target, .. }
            | Action::Revoke { target, .. }
            | Action::Kick { target, .. }
            | Action::Unban { target } => Some(*target),
            Action::Genesis
            | Action::Post { .. }
            | Action::Invite { .. }
            | Action::RevokeInvite { .. }
            | Action::Join { .. }
            | Action::ChannelCreate { .. }
            | Action::ChannelEdit { .. }
            | Action::ChannelDelete { .. }
            | Action::ChannelTopic { .. }
            | Action::AgeClaim { .. }
            | Action::ServerEdit { .. }
            | Action::ServerIcon { .. }
            | Action::ServerDescription { .. }
            | Action::SecretRotation { .. }
            | Action::ServerAgeLimit { .. }
            | Action::Leave { .. }
            | Action::ServerClose => None,
        }
    }

    /// The actor whose role history this action writes to, if any: the
    /// target, or the author of a join or a leave.
    fn subject(&self, author: Actor) -> Option<Actor> {
        match self {
            Action::Join { .. } | Action::Leave { .. } => Some(author),
            _ => self.target(),
        }
    }

    /// The channel a channel create, edit or delete is about.
    fn channel(&self) -> Option<ChannelId> {
        match self {
            Action::ChannelCreate { channel, .. }
            | Action::ChannelEdit { channel, .. }
            | Action::ChannelDelete { channel }
            | Action::ChannelTopic { channel, .. } => Some(*channel),
            _ => None,
        }
    }

    /// The invite a join or revoke-invite names.
    fn invite(&self) -> Option<RecordId> {
        match self {
            Action::RevokeInvite { invite } | Action::Join { invite } => Some(*invite),
            _ => None,
        }
    }

    /// Needs a rank above member; a revoke voids these when concurrent.
    fn is_privileged(&self) -> bool {
        self.target().is_some()
            || matches!(
                self,
                Action::Invite { .. }
                    | Action::RevokeInvite { .. }
                    | Action::ChannelCreate { .. }
                    | Action::ChannelEdit { .. }
                    | Action::ChannelDelete { .. }
                    | Action::ChannelTopic { .. }
                    | Action::ServerEdit { .. }
                    | Action::ServerIcon { .. }
                    | Action::ServerDescription { .. }
                    | Action::SecretRotation { .. }
                    | Action::ServerAgeLimit { .. }
                    | Action::ServerClose
            )
    }

    fn is_removal(&self) -> bool {
        matches!(self, Action::Revoke { .. } | Action::Kick { .. })
    }
}

/// The channel heads a revoke, kick or leave was signed on. A channel
/// usually has several concurrent heads, and the remover has seen them all,
/// so a cut may name several heads per channel. Once the removal is
/// accepted, a channel record of the target survives if it is an ancestor
/// of any head of its channel in the cut; the rest of the target's records
/// in that channel are voided (GAP-2, B4-4). A channel the cut doesn't name
/// is not voided at all.
///
/// Encoding (see `records::CUT_BYTES`): `count u8`, then `count` pairs of
/// (channel ID, head record ID), strictly ascending by (channel, head), at
/// most `records::MAX_CUT_ENTRIES` pairs in total. Anything else doesn't
/// parse, so each cut has one encoding.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cut(Vec<(ChannelId, RecordId)>);

impl Cut {
    /// A cut naming `heads`, sorted and deduplicated; `None` if more than
    /// `records::MAX_CUT_ENTRIES` distinct pairs remain.
    pub fn new(mut heads: Vec<(ChannelId, RecordId)>) -> Option<Cut> {
        heads.sort();
        heads.dedup();
        (heads.len() <= MAX_CUT_ENTRIES).then_some(Cut(heads))
    }

    /// Every (channel, head) pair, in ascending order.
    pub fn heads(&self) -> &[(ChannelId, RecordId)] {
        &self.0
    }

    /// The heads the cut names for `channel`; empty if it names none.
    pub fn heads_of(&self, channel: ChannelId) -> impl Iterator<Item = RecordId> + '_ {
        let start = self.0.partition_point(|(c, _)| *c < channel);
        self.0[start..].iter().take_while(move |(c, _)| *c == channel).map(|(_, head)| *head)
    }

    /// Whether the cut names `channel` at all.
    pub fn names(&self, channel: ChannelId) -> bool {
        self.heads_of(channel).next().is_some()
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.push(u8::try_from(self.0.len()).expect("at most MAX_CUT_ENTRIES"));
        for (channel, head) in &self.0 {
            out.extend_from_slice(channel.as_bytes());
            out.extend_from_slice(head.as_bytes());
        }
    }

    fn parse(bytes: &[u8]) -> Option<Cut> {
        let (&count, pairs) = bytes.split_first()?;
        let count = usize::from(count);
        if count > MAX_CUT_ENTRIES || pairs.len() != count * 64 {
            return None;
        }
        let heads: Vec<(ChannelId, RecordId)> = pairs
            .chunks_exact(64)
            .map(|pair| {
                let (channel, head) = pair.split_at(32);
                let channel = ChannelId::from_bytes(channel.try_into().expect("32 bytes"));
                (channel, RecordId::from_bytes(head.try_into().expect("32 bytes")))
            })
            .collect();
        heads.windows(2).all(|pair| pair[0] < pair[1]).then_some(Cut(heads))
    }
}

/// GAP-29 RA-5: a personal invite (`for_key`) expires at most this long
/// after its own `ts` (72 h). Clients default to 24 h.
pub const PERSONAL_INVITE_MAX_MS: u64 = 72 * 60 * 60 * 1000;

/// Most Unicode code points in a channel name, the same limit as the UI.
pub const MAX_CHANNEL_NAME: usize = 32;

/// Whether `name` can name a channel: 1 to [`MAX_CHANNEL_NAME`] code points,
/// and [`display_text_ok`].
pub fn channel_name_ok(name: &str) -> bool {
    (1..=MAX_CHANNEL_NAME).contains(&name.chars().count()) && display_text_ok(name)
}

/// Most Unicode code points in a channel topic (G-14). The body also caps it
/// at `records::MAX_CHANNEL_TOPIC_BYTES` bytes.
pub const MAX_CHANNEL_TOPIC: usize = 256;

/// Whether `topic` can be a channel's topic: one line, trimmed, 1 to
/// [`MAX_CHANNEL_TOPIC`] code points and at most
/// `records::MAX_CHANNEL_TOPIC_BYTES` bytes, and the strict
/// [`display_text_ok`]. Trimmed means by `str::trim`, Unicode White_Space
/// (`char::is_whitespace`), the one definition [`channel_topic`] uses too.
/// One line: control characters are refused by `display_text_ok`, and the
/// line and paragraph separators U+2028 and U+2029 here. An empty topic
/// (clearing it) is checked by the caller.
pub fn channel_topic_ok(topic: &str) -> bool {
    !topic.is_empty()
        && topic.trim() == topic
        && topic.len() <= records::MAX_CHANNEL_TOPIC_BYTES
        && topic.chars().count() <= MAX_CHANNEL_TOPIC
        && !topic.contains(['\u{2028}', '\u{2029}'])
        && display_text_ok(topic)
}

/// What a user's topic becomes on the wire: trimmed the way
/// [`channel_topic_ok`] checks it, `Some("")` to clear it, or `None` when
/// it can't be a topic. The API and the parser share this one rule.
pub fn channel_topic(raw: &str) -> Option<String> {
    let topic = raw.trim();
    (topic.is_empty() || channel_topic_ok(topic)).then(|| topic.to_owned())
}

/// G-51: the longest side of a server icon, in pixels.
pub const ICON_SIDE_MAX: u32 = 128;

/// G-51: a server icon, a still PNG or WebP checked by
/// [`image::still_size`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Icon {
    pub kind: image::ImageType,
    pub bytes: Vec<u8>,
}

/// G-51: most Unicode code points in a server description. The body also
/// caps it at `records::MAX_SERVER_DESCRIPTION_BYTES` bytes.
pub const MAX_SERVER_DESCRIPTION: usize = 500;
/// G-51: most lines in a server description.
pub const MAX_SERVER_DESCRIPTION_LINES: usize = 5;

/// G-51 (Tech Lead and Security Lead on #547): whether `text` can be a
/// server's description, shared by the API and the parser:
/// - 1 to [`MAX_SERVER_DESCRIPTION`] code points and at most
///   `records::MAX_SERVER_DESCRIPTION_BYTES` bytes, trimmed;
/// - lines split by `\n` only, at most [`MAX_SERVER_DESCRIPTION_LINES`];
///   no `\r` or U+2028/2029 (the strict rule refuses them);
/// - no leading or trailing blank line, and at most one empty line in a
///   row;
/// - every line passes the strict [`display_text_ok`], with no trailing
///   whitespace (Tech Lead on #553: one encoding per description).
///
/// An empty description (clearing it) is checked by the caller.
pub fn server_description_ok(text: &str) -> bool {
    if text.is_empty()
        || text.trim() != text
        || text.len() > records::MAX_SERVER_DESCRIPTION_BYTES
        || text.chars().count() > MAX_SERVER_DESCRIPTION
    {
        return false;
    }
    let lines: Vec<&str> = text.split('\n').collect();
    lines.len() <= MAX_SERVER_DESCRIPTION_LINES
        && lines.windows(2).all(|w| !(w[0].is_empty() && w[1].is_empty()))
        && lines.iter().all(|line| {
            line.trim_end() == *line && display_text_ok(line) && !line.contains(['\u{2028}', '\u{2029}'])
        })
}

/// Most Unicode code points in a server name, the same limit as
/// `createServer`.
pub const MAX_SERVER_NAME: usize = 100;

/// Whether `name` can name a server: trimmed, 1 to [`MAX_SERVER_NAME`] code
/// points, and the strict [`display_text_ok`] (never [`display_name_ok`]:
/// it is in a control record every member renders).
pub fn server_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= MAX_SERVER_NAME
        && display_text_ok(name)
}

/// A `ServerEdit` body after its history byte. Unknown fields are ignored.
#[derive(serde::Deserialize)]
struct ServerEditBody {
    v: u32,
    name: String,
}

/// Whether text other people see as a name (a channel, a display name, a
/// server name) is free of characters that change how text around it looks
/// or hide what it says (B23, QA-06, QA-13):
/// - bidi controls: embeddings and overrides U+202A–202E, isolates
///   U+2066–2069, and the marks U+200E, U+200F and U+061C;
/// - other control characters (C0, DEL, C1);
/// - zero-width characters: U+200B–200D, U+2060 and U+FEFF. That includes
///   the zero-width joiner, so emoji joined into one (a family, a flag with
///   a modifier) are refused in names.
///
/// Right-to-left text needs none of these: "כללי" and "general" both pass.
/// Channel and server names use this strict rule; a person's display name
/// uses [`display_name_ok`].
pub fn display_text_ok(text: &str) -> bool {
    !text.chars().any(hides_text)
}

/// Like [`display_text_ok`], for a person's display name (B23-z), with one
/// exception: a zero-width joiner (U+200D) is allowed inside an emoji ZWJ
/// sequence, so "👨‍👩‍👧" or "👩🏽‍💻" can be a name. Each ZWJ must join two
/// `Extended_Pictographic` emoji; the one before it may carry a skin-tone
/// modifier (U+1F3FB–1F3FF), then a variation selector-16 (U+FE0F), as in
/// "❤️". A leading or trailing ZWJ, two in a row, or one next to anything
/// else (a letter, a space, a skin tone alone) is refused. Every other rule
/// of [`display_text_ok`] still applies.
pub fn display_name_ok(name: &str) -> bool {
    let chars: Vec<char> = name.chars().collect();
    chars.iter().enumerate().all(|(i, &c)| {
        if c != ZWJ {
            return !hides_text(c);
        }
        let mut before = chars[..i].iter().rev().copied().peekable();
        before.next_if_eq(&'\u{FE0F}');
        before.next_if(|c| is_skin_tone(*c));
        let joins_left = before.next().is_some_and(is_extended_pictographic);
        let joins_right = chars.get(i + 1).copied().is_some_and(is_extended_pictographic);
        joins_left && joins_right
    })
}

const ZWJ: char = '\u{200D}';

/// The characters [`display_text_ok`] refuses.
fn hides_text(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{061C}'
                | '\u{200B}'..='\u{200D}'
                | '\u{2060}'
                | '\u{FEFF}'
        )
}

fn is_skin_tone(c: char) -> bool {
    matches!(c, '\u{1F3FB}'..='\u{1F3FF}')
}

/// Unicode's `Extended_Pictographic` property (emoji-data.txt, Unicode 15.1),
/// as sorted, disjoint ranges. The skin-tone modifiers U+1F3FB–1F3FF are not
/// in it.
const EXTENDED_PICTOGRAPHIC: &[(u32, u32)] = &[
    (0x00A9, 0x00A9),
    (0x00AE, 0x00AE),
    (0x203C, 0x203C),
    (0x2049, 0x2049),
    (0x2122, 0x2122),
    (0x2139, 0x2139),
    (0x2194, 0x2199),
    (0x21A9, 0x21AA),
    (0x231A, 0x231B),
    (0x2328, 0x2328),
    (0x2388, 0x2388),
    (0x23CF, 0x23CF),
    (0x23E9, 0x23F3),
    (0x23F8, 0x23FA),
    (0x24C2, 0x24C2),
    (0x25AA, 0x25AB),
    (0x25B6, 0x25B6),
    (0x25C0, 0x25C0),
    (0x25FB, 0x25FE),
    (0x2600, 0x2605),
    (0x2607, 0x2612),
    (0x2614, 0x2685),
    (0x2690, 0x2705),
    (0x2708, 0x2712),
    (0x2714, 0x2714),
    (0x2716, 0x2716),
    (0x271D, 0x271D),
    (0x2721, 0x2721),
    (0x2728, 0x2728),
    (0x2733, 0x2734),
    (0x2744, 0x2744),
    (0x2747, 0x2747),
    (0x274C, 0x274C),
    (0x274E, 0x274E),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2763, 0x2767),
    (0x2795, 0x2797),
    (0x27A1, 0x27A1),
    (0x27B0, 0x27B0),
    (0x27BF, 0x27BF),
    (0x2934, 0x2935),
    (0x2B05, 0x2B07),
    (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x3030, 0x3030),
    (0x303D, 0x303D),
    (0x3297, 0x3297),
    (0x3299, 0x3299),
    (0x1F000, 0x1F0FF),
    (0x1F10D, 0x1F10F),
    (0x1F12F, 0x1F12F),
    (0x1F16C, 0x1F171),
    (0x1F17E, 0x1F17F),
    (0x1F18E, 0x1F18E),
    (0x1F191, 0x1F19A),
    (0x1F1AD, 0x1F1E5),
    (0x1F201, 0x1F20F),
    (0x1F21A, 0x1F21A),
    (0x1F22F, 0x1F22F),
    (0x1F232, 0x1F23A),
    (0x1F23C, 0x1F23F),
    (0x1F249, 0x1F3FA),
    (0x1F400, 0x1F53D),
    (0x1F546, 0x1F64F),
    (0x1F680, 0x1F6FF),
    (0x1F774, 0x1F77F),
    (0x1F7D5, 0x1F7FF),
    (0x1F80C, 0x1F80F),
    (0x1F848, 0x1F84F),
    (0x1F85A, 0x1F85F),
    (0x1F888, 0x1F88F),
    (0x1F8AE, 0x1F8FF),
    (0x1F90C, 0x1F93A),
    (0x1F93C, 0x1F945),
    (0x1F947, 0x1FAFF),
    (0x1FC00, 0x1FFFD),
];

fn is_extended_pictographic(c: char) -> bool {
    let c = u32::from(c);
    EXTENDED_PICTOGRAPHIC
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Signs a control-log record carrying `action`.
pub fn sign_control(
    key: &SigningKey,
    server: ServerId,
    seq: u64,
    deps: Vec<RecordId>,
    ts: u64,
    action: &Action,
) -> Result<Record, RecordError> {
    Draft {
        server,
        scope: Scope::Control,
        seq,
        deps,
        auth_deps: Vec::new(),
        ts,
        kind: action.kind(),
        body: action.body(),
    }
    .sign(key)
}

/// Creates a new server: signs its genesis with the owner's key. The server
/// ID is derived from that key and `nonce` (pick a fresh random one per
/// server), so nobody else can write a genesis for it.
pub fn sign_genesis(
    key: &SigningKey,
    nonce: [u8; GENESIS_NONCE_LEN],
    ts: u64,
    metadata: &[u8],
) -> Result<Record, RecordError> {
    let owner = PublicKey::from_bytes(key.verifying_key().to_bytes());
    Draft {
        server: ServerId::derive(&owner, &nonce),
        scope: Scope::Control,
        seq: 0,
        deps: Vec::new(),
        auth_deps: Vec::new(),
        ts,
        kind: Kind::Genesis,
        body: [&nonce[..], metadata].concat(),
    }
    .sign(key)
}

/// Creates a new server with its first channel (UX-04): the genesis, then
/// the owner's `ChannelCreate` of `general` named `name`, in the creator's
/// language ("general", "כללי"). The name is stored, so it doesn't change
/// with anyone's UI language later. `name` must pass [`channel_name_ok`],
/// or the channel record is never accepted.
pub fn sign_new_server(
    key: &SigningKey,
    nonce: [u8; GENESIS_NONCE_LEN],
    ts: u64,
    metadata: &[u8],
    general: ChannelId,
    name: &str,
) -> Result<[Record; 2], RecordError> {
    let genesis = sign_genesis(key, nonce, ts, metadata)?;
    let create = Action::ChannelCreate { channel: general, adult: false, name: name.to_owned() };
    let channel = sign_control(key, genesis.server(), 1, vec![genesis.id()], ts, &create)?;
    Ok([genesis, channel])
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub owner: Option<Actor>,
    pub roles: BTreeMap<Actor, Role>,
    pub kicked: BTreeSet<Actor>,
    /// The kicked actors and the kick that removed each one, for the owner's
    /// list of removed accounts (`listRemovedMembers`); the kick record's `ts`
    /// is when it happened.
    pub removed: BTreeMap<Actor, RecordId>,
    /// Current members, the owner included. This is the member set
    /// `groupkeys` rotates to.
    pub members: BTreeSet<Actor>,
    /// Accepted invites by record ID.
    pub invites: BTreeMap<RecordId, Invite>,
    /// Actors whose latest accepted age claim, in linear order, is 18+.
    pub adults: BTreeSet<Actor>,
    /// Created channels by ID.
    pub channels: BTreeMap<ChannelId, Channel>,
    /// G-14: live channels' topics, the latest accepted in linear order;
    /// a cleared or never-set topic is absent.
    pub topics: BTreeMap<ChannelId, String>,
    /// B7-k: per live channel, the latest accepted plain → 18+ transition in
    /// linear order: an 18+ `ChannelCreate`, or a `ChannelEdit` that turned it 18+
    /// (renaming an 18+ channel doesn't move it). A channel turned plain
    /// keeps its entry (the next 18+ edit replaces it); a deleted channel's
    /// goes. `core/api` drops 18+ channel records whose deps don't reach it
    /// unless their author is an adult now.
    pub adult_edits: BTreeMap<ChannelId, RecordId>,
    /// Deleted channels: their IDs aren't created again.
    pub deleted_channels: BTreeSet<ChannelId>,
    /// G-51: the latest accepted icon in linear order; `None` when cleared or
    /// never set.
    pub server_icon: Option<Icon>,
    /// G-51: the latest accepted description in linear order; `None` when
    /// cleared or never set.
    pub server_description: Option<String>,
    /// T17: accepted `SecretRotation` parts, in linear order. G-53r-2: the
    /// parts of a rotation (one author, one rotation ID) that don't all name
    /// the same `replaces` are left out, every one of them.
    pub secret_rotations: Vec<RecordId>,
    /// G-52: the latest accepted age limit in linear order (0, 16 or 18);
    /// `None` keeps the genesis value.
    pub age_limit: Option<u8>,
    /// G-52: the latest accepted change that raised the limit to 18 from
    /// anything else (the genesis value counts as not 18 here). `core/api`
    /// requires an 18+ server's channel records to reach the later of this
    /// and the channel's own 18+ edit (Security Lead on #590).
    pub age_raise: Option<RecordId>,
    /// The latest accepted rename in linear order; `None` keeps the genesis
    /// name.
    pub server_name: Option<String>,
    /// The accepted `ServerClose`: the server is deleted, and only the
    /// close's causal past is accepted.
    pub closed: Option<RecordId>,
    /// Accepted posts, in display order.
    pub posts: Vec<RecordId>,
    pub accepted: BTreeSet<RecordId>,
}

/// A created channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub name: String,
    /// 18+: hidden from members without an 18+ claim (ש-12).
    pub adult: bool,
    /// The server's #general: it can't be deleted (ש-20).
    pub general: bool,
    /// The `ChannelCreate` record.
    pub created: RecordId,
}

/// An accepted invite and how it has been used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invite {
    pub author: Actor,
    /// 0 for never.
    pub expires_ms: u64,
    /// 0 for unlimited.
    pub max_uses: u32,
    /// A personal invite: only this key joins through it (GAP-29 RA-5).
    pub for_key: Option<Actor>,
    /// Accepted joins through it.
    pub uses: u32,
    pub revoked: bool,
}

impl State {
    pub fn role(&self, actor: Actor) -> Role {
        self.role_of(actor)
    }

    pub fn is_member(&self, actor: Actor) -> bool {
        self.members.contains(&actor)
    }
}

/// The parts of the state that decide whether a record is permitted.
trait View {
    fn owner(&self) -> Option<Actor>;
    fn assigned_role(&self, actor: Actor) -> Role;
    fn is_kicked(&self, actor: Actor) -> bool;
    /// Joined and not removed since; the owner is a member regardless.
    fn has_joined(&self, actor: Actor) -> bool;
    /// An accepted invite as it stands at this point.
    fn invite(&self, id: RecordId) -> Option<Invite>;
    /// Where the channel stands at this point.
    fn channel(&self, id: ChannelId) -> ChannelStatus;
    /// Whether any channel has been created at this point. A server without
    /// channel records (made before #113) keeps a derived #general.
    fn has_channels(&self) -> bool;
    /// G-52: the actor's latest accepted age claim at this point says 18+.
    fn is_adult(&self, actor: Actor) -> bool;

    fn role_of(&self, actor: Actor) -> Role {
        if self.owner() == Some(actor) {
            Role::Owner
        } else {
            self.assigned_role(actor)
        }
    }

    fn is_member(&self, actor: Actor) -> bool {
        self.owner() == Some(actor) || self.has_joined(actor)
    }
}

impl View for State {
    fn owner(&self) -> Option<Actor> {
        self.owner
    }

    fn assigned_role(&self, actor: Actor) -> Role {
        self.roles.get(&actor).copied().unwrap_or(Role::Member)
    }

    fn is_kicked(&self, actor: Actor) -> bool {
        self.kicked.contains(&actor)
    }

    fn has_joined(&self, actor: Actor) -> bool {
        self.members.contains(&actor)
    }

    fn invite(&self, id: RecordId) -> Option<Invite> {
        self.invites.get(&id).copied()
    }

    fn channel(&self, id: ChannelId) -> ChannelStatus {
        match self.channels.get(&id) {
            Some(channel) => ChannelStatus::Live { general: channel.general },
            None if self.deleted_channels.contains(&id) => ChannelStatus::Deleted,
            None => ChannelStatus::Never,
        }
    }

    fn has_channels(&self) -> bool {
        !self.channels.is_empty() || !self.deleted_channels.is_empty()
    }

    fn is_adult(&self, actor: Actor) -> bool {
        self.adults.contains(&actor)
    }
}

/// A channel at a point in the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelStatus {
    Never,
    Live { general: bool },
    Deleted,
}

/// What `permitted` needs beyond the state: whether a record saw a kick.
trait Causal {
    /// The accepted kick that removed `actor`, while it stands.
    fn kick_of(&self, actor: Actor) -> Option<RecordId>;
    /// Whether `ancestor` is a causal ancestor of `record`.
    fn saw(&self, ancestor: RecordId, record: &Record) -> bool;
}

/// The reference fold's view at position `at`: the state so far, and the
/// graph for ancestry.
struct FoldView<'g, 'a> {
    state: &'g State,
    graph: &'g Graph<'a>,
    at: usize,
}

impl View for FoldView<'_, '_> {
    fn owner(&self) -> Option<Actor> {
        self.state.owner()
    }
    fn assigned_role(&self, actor: Actor) -> Role {
        self.state.assigned_role(actor)
    }
    fn is_kicked(&self, actor: Actor) -> bool {
        View::is_kicked(self.state, actor)
    }
    fn has_joined(&self, actor: Actor) -> bool {
        self.state.has_joined(actor)
    }
    fn invite(&self, id: RecordId) -> Option<Invite> {
        self.state.invite(id)
    }
    fn channel(&self, id: ChannelId) -> ChannelStatus {
        self.state.channel(id)
    }
    fn has_channels(&self) -> bool {
        self.state.has_channels()
    }
    fn is_adult(&self, actor: Actor) -> bool {
        self.state.is_adult(actor)
    }
}

impl Causal for FoldView<'_, '_> {
    fn kick_of(&self, actor: Actor) -> Option<RecordId> {
        self.state.removed.get(&actor).copied()
    }

    /// Walks back from the record at `at`; ancestors come earlier in the
    /// linear order. Only unbans ask, so this stays rare.
    fn saw(&self, ancestor: RecordId, _record: &Record) -> bool {
        self.graph.saw(self.at, ancestor)
    }
}

fn permitted(view: &(impl View + Causal), record: &Record, action: &Action) -> bool {
    let author = record.author();
    if view.is_kicked(author) {
        return false;
    }
    if *action == Action::Genesis {
        return view.owner().is_none() && record.deps().is_empty();
    }
    if view.owner().is_none() {
        return false;
    }
    let author_role = view.role_of(author);
    match action {
        Action::Genesis => unreachable!("handled above"),
        // Grants only promote. A demotion has to be a revoke (then a new
        // grant if wanted), so it voids the target's concurrent privileged
        // records like any revoke: a demoted moderator can't backdate a kick.
        Action::Grant { target, role } => {
            author_role > *role
                && *role > view.role_of(*target)
                && !view.is_kicked(*target)
                && view.is_member(*target)
        }
        Action::Revoke { target, .. } => {
            let target_role = view.role_of(*target);
            author_role > target_role && target_role > Role::Member
        }
        Action::Kick { target, .. } => {
            author_role >= Role::Moderator
                && author_role > view.role_of(*target)
                && !view.is_kicked(*target)
        }
        Action::Post { .. } => view.is_member(author),
        // A personal invite is single-use and short-lived (GAP-29 RA-5).
        Action::Invite { expires_ms, max_uses, for_key } => {
            author_role >= Role::Moderator
                && (for_key.is_none()
                    || (*max_uses == 1
                        && *expires_ms > record.ts()
                        && *expires_ms - record.ts() <= PERSONAL_INVITE_MAX_MS))
        }
        Action::RevokeInvite { invite } => {
            record.deps().contains(invite)
                && view.invite(*invite).is_some_and(|invite| {
                    !invite.revoked
                        && (invite.author == author || author_role > view.role_of(invite.author))
                })
        }
        Action::Join { invite } => {
            record.deps().contains(invite)
                && !view.is_member(author)
                && view.invite(*invite).is_some_and(|invite| {
                    !invite.revoked
                        && !view.is_kicked(invite.author)
                        // Refused before it counts a use: a leaked personal
                        // link can't be burnt by another key (RA-5).
                        && invite.for_key.is_none_or(|key| key == author)
                        && (invite.max_uses == 0 || invite.uses < invite.max_uses)
                        && (invite.expires_ms == 0 || record.ts() <= invite.expires_ms)
                })
        }
        // Undoing a kick is the owner's alone (spec B11, ש-4), and only a
        // kick it saw (GAP-29 RA-3): an unban concurrent with the kick, from
        // a stale owner device, would void the key's records the kick had
        // seen.
        Action::Unban { target } => {
            author_role == Role::Owner
                && view.kick_of(*target).is_some_and(|kick| view.saw(kick, record))
        }
        // In the MVP only the owner manages channels (ש-10), and a channel ID
        // is created once.
        Action::ChannelCreate { channel, .. } => {
            author_role == Role::Owner && view.channel(*channel) == ChannelStatus::Never
        }
        Action::ChannelEdit { channel, .. } => {
            author_role == Role::Owner
                && matches!(view.channel(*channel), ChannelStatus::Live { .. })
        }
        // #general can't be deleted (ש-20).
        Action::ChannelDelete { channel } => {
            author_role == Role::Owner
                && view.channel(*channel) == ChannelStatus::Live { general: false }
        }
        // G-14: the owner or an admin sets a live channel's topic.
        Action::ChannelTopic { channel, .. } => {
            author_role >= Role::Admin
                && matches!(view.channel(*channel), ChannelStatus::Live { .. })
        }
        // A member claims their own age.
        Action::AgeClaim { .. } => view.is_member(author),
        // Renaming is the owner's or an admin's.
        // G-51: the icon and description too.
        Action::ServerEdit { .. } | Action::ServerIcon { .. } | Action::ServerDescription { .. } => {
            author_role >= Role::Admin
        }
        // T17: who may rotate a channel key may rotate the server secret.
        Action::SecretRotation { .. } => author_role >= Role::Moderator && view.is_member(author),
        // G-52: the owner alone; 18+ only from an adult owner (PO on #512).
        Action::ServerAgeLimit { min } => author_role == Role::Owner && (*min < 18 || view.is_adult(author)),
        // A member leaves, but the owner can't (no ownership transfer in v1),
        // and a kicked key can't (refused above), so a ban survives.
        Action::Leave { .. } => view.is_member(author) && author_role != Role::Owner,
        // Only the owner deletes the server. Which close wins is decided before
        // the fold (see `full_run`).
        Action::ServerClose => author_role == Role::Owner,
    }
}

/// What an accepted record left its subject with. Every write is a full
/// snapshot: a role above member implies membership (grants need a member,
/// and kicks reset the role), so no write depends on the state before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Write {
    record: RecordId,
    role: Role,
    kicked: bool,
    member: bool,
}

/// Applies an accepted genesis, privileged record or join to the roles and
/// members. Posts are left to the caller, which knows where they go in
/// display order, and so are invite uses.
fn apply(state: &mut State, record: &Record, action: &Action) -> Option<(Actor, Write)> {
    let write = |role, kicked, member| Write { record: record.id(), role, kicked, member };
    match action {
        Action::Genesis => {
            state.owner = Some(record.author());
            state.members.insert(record.author());
            None
        }
        Action::Grant { target, role } => {
            // Never Member: grants only promote.
            state.roles.insert(*target, *role);
            Some((*target, write(*role, false, true)))
        }
        Action::Revoke { target, .. } => {
            // Only roles above member are revoked, so the target is a member.
            state.roles.remove(target);
            Some((*target, write(Role::Member, false, true)))
        }
        Action::Kick { target, .. } => {
            state.roles.remove(target);
            state.kicked.insert(*target);
            state.members.remove(target);
            state.removed.insert(*target, record.id());
            Some((*target, write(Role::Member, true, false)))
        }
        Action::Join { .. } => {
            state.members.insert(record.author());
            Some((record.author(), write(Role::Member, false, true)))
        }
        Action::Unban { target } => {
            // Not a member again: they rejoin through an invite.
            state.kicked.remove(target);
            state.removed.remove(target);
            Some((*target, write(Role::Member, false, false)))
        }
        Action::Leave { .. } => {
            // The role ends with the leave; a rejoin starts as a member.
            state.roles.remove(&record.author());
            state.members.remove(&record.author());
            Some((record.author(), write(Role::Member, false, false)))
        }
        Action::Post { .. }
        | Action::Invite { .. }
        | Action::RevokeInvite { .. }
        | Action::ChannelCreate { .. }
        | Action::ChannelEdit { .. }
        | Action::ChannelDelete { .. }
        | Action::ChannelTopic { .. }
        | Action::AgeClaim { .. }
        | Action::ServerEdit { .. }
        | Action::ServerIcon { .. }
        | Action::ServerDescription { .. }
        | Action::SecretRotation { .. }
        | Action::ServerAgeLimit { .. }
        | Action::ServerClose => None,
    }
}

/// G-53r-2: leaves out every part of a rotation (one author, one rotation ID)
/// whose parts don't all name the same `replaces`. Shared by the reference
/// run and the incremental resolver, so both agree.
pub(crate) fn drop_split_rotations<'a>(ids: &mut Vec<RecordId>, record: impl Fn(&RecordId) -> Option<&'a Record>) {
    let key = |id: &RecordId| {
        let record = record(id)?;
        match Action::from_record(record)? {
            Action::SecretRotation { rotation, replaces, .. } => Some(((record.author(), rotation), replaces)),
            _ => None,
        }
    };
    let mut named: HashMap<(PublicKey, RecordId), [u8; 32]> = HashMap::new();
    let mut split: HashSet<(PublicKey, RecordId)> = HashSet::new();
    for (group, replaces) in ids.iter().filter_map(key) {
        if *named.entry(group).or_insert(replaces) != replaces {
            split.insert(group);
        }
    }
    if !split.is_empty() {
        ids.retain(|id| key(id).is_none_or(|(group, _)| !split.contains(&group)));
    }
}

/// Applies an accepted rename or close: the latest rename in linear order
/// counts.
fn apply_server(state: &mut State, record: &Record, action: &Action) {
    match action {
        Action::ServerEdit { name } => state.server_name = Some(name.clone()),
        Action::ServerIcon { icon } => state.server_icon = icon.clone(),
        Action::ServerDescription { text } => {
            state.server_description = (!text.is_empty()).then(|| text.clone());
        }
        Action::ServerClose => state.closed = Some(record.id()),
        Action::SecretRotation { .. } => state.secret_rotations.push(record.id()),
        Action::ServerAgeLimit { min } => {
            if *min == 18 && state.age_limit != Some(18) {
                state.age_raise = Some(record.id());
            }
            state.age_limit = Some(*min);
        }
        _ => {}
    }
}

/// Applies an accepted age claim: the latest one in linear order counts.
fn apply_age(state: &mut State, record: &Record, action: &Action) {
    if let Action::AgeClaim { adult } = action {
        if *adult {
            state.adults.insert(record.author());
        } else {
            state.adults.remove(&record.author());
        }
    }
}

/// Applies an accepted channel create, edit or delete to the state.
fn apply_channel(state: &mut State, record: &Record, action: &Action) {
    match action {
        Action::ChannelCreate { channel, adult, name } => {
            // The first channel is #general.
            let general = !state.has_channels();
            let entry =
                Channel { name: name.clone(), adult: *adult, general, created: record.id() };
            state.channels.insert(*channel, entry);
            if *adult {
                state.adult_edits.insert(*channel, record.id());
            }
        }
        Action::ChannelEdit { channel, adult, name } => {
            if let Some(entry) = state.channels.get_mut(channel) {
                // Only a plain → 18+ transition is recorded: renaming a
                // channel that's already 18+ doesn't move it (Security Lead
                // on #551).
                if *adult && !entry.adult {
                    state.adult_edits.insert(*channel, record.id());
                }
                entry.name = name.clone();
                entry.adult = *adult;
            }
        }
        Action::ChannelDelete { channel } => {
            state.channels.remove(channel);
            state.deleted_channels.insert(*channel);
            state.topics.remove(channel);
            state.adult_edits.remove(channel);
        }
        // G-14: the latest accepted topic in linear order counts.
        Action::ChannelTopic { channel, topic } => {
            if topic.is_empty() {
                state.topics.remove(channel);
            } else {
                state.topics.insert(*channel, topic.clone());
            }
        }
        _ => {}
    }
}

/// Updates the invites for an accepted invite, revoke-invite or join, as
/// the linear-order fold reaches it.
fn apply_invite(state: &mut State, record: &Record, action: &Action) {
    match action {
        Action::Invite { expires_ms, max_uses, for_key } => {
            state.invites.insert(
                record.id(),
                Invite {
                    author: record.author(),
                    expires_ms: *expires_ms,
                    max_uses: *max_uses,
                    for_key: *for_key,
                    uses: 0,
                    revoked: false,
                },
            );
        }
        Action::RevokeInvite { invite } => {
            if let Some(invite) = state.invites.get_mut(invite) {
                invite.revoked = true;
            }
        }
        Action::Join { invite } => {
            if let Some(invite) = state.invites.get_mut(invite) {
                invite.uses = invite.uses.saturating_add(1);
            }
        }
        _ => {}
    }
}

/// Computes the server state from a set of control records. Records whose
/// deps aren't all in the set, and records of any other server, are ignored.
pub fn resolve(server: ServerId, records: &[Record]) -> State {
    full_run(server, records).state
}

/// Everything the reference resolution learns on the way to the state. The
/// incremental resolver keeps these up to date so it can tell when a new
/// record would change the outcome of earlier passes.
struct Run {
    order: Vec<RecordId>,
    state: State,
    /// Records voided in any pass.
    excluded: HashSet<RecordId>,
    /// Kicks and revokes accepted in any pass, by target.
    kick_targets: HashMap<Actor, Vec<RecordId>>,
    revoke_targets: HashMap<Actor, Vec<RecordId>>,
    /// Unbans accepted in any pass, by target (GAP-29 RA-3).
    unban_targets: HashMap<Actor, Vec<RecordId>>,
    /// Invites with a revoke-invite accepted in any pass.
    revoked_invites: HashSet<RecordId>,
    /// Actors whose role history differs between passes: some pass accepted
    /// a privileged record about them that the final pass didn't, or the
    /// other way round. Only the final pass's history is kept. When every
    /// pass accepted the same first kick of the actor and their history only
    /// differs before it, it is the same in all passes from that kick on: the
    /// kick is kept as the bound.
    unsettled: HashMap<Actor, Option<RecordId>>,
    /// Same, for the genesis: ownership differed between passes.
    owner_unsettled: bool,
    /// Final pass: the writes each actor received, in linear order.
    writes: HashMap<Actor, Vec<Write>>,
    genesis: Option<RecordId>,
}

fn full_run<'a>(server: ServerId, records: impl IntoIterator<Item = &'a Record>) -> Run {
    let by_id: HashMap<RecordId, &Record> = records
        .into_iter()
        .filter(|r| r.server() == server && r.scope() == Scope::Control)
        .map(|r| (r.id(), r))
        .collect();
    let order = linear_order(&by_id);
    // A deleted server: only the first close and its causal past count.
    // That past is closed under ancestry, so its linear order is the full
    // order restricted to it.
    if let Some(past) = closed_past(&by_id, &order) {
        let kept: HashMap<RecordId, &Record> =
            by_id.iter().filter(|(id, _)| past.contains(*id)).map(|(id, r)| (*id, *r)).collect();
        let mut run = resolve_set(&kept, linear_order(&kept));
        run.excluded.extend(order.iter().filter(|id| !past.contains(*id)));
        run.order = order;
        return run;
    }
    resolve_set(&by_id, order)
}

/// The causal past of the first `ServerClose` in linear order that the owner
/// signed with the genesis among its ancestors, the close included; `None`
/// while the server is open. The owner is the author of the first genesis,
/// as in the fold, and the owner can't be removed, so this close is accepted
/// in every pass: no other record decides it.
fn closed_past(
    by_id: &HashMap<RecordId, &Record>,
    order: &[RecordId],
) -> Option<HashSet<RecordId>> {
    let genesis = order
        .iter()
        .map(|id| by_id[id])
        .find(|r| r.kind() == Kind::Genesis && r.deps().is_empty())?;
    order.iter().map(|id| by_id[id]).find_map(|record| {
        if record.kind() != Kind::ServerClose
            || record.author() != genesis.author()
            || Action::from_record(record) != Some(Action::ServerClose)
        {
            return None;
        }
        let mut past = HashSet::from([record.id()]);
        let mut stack = record.deps().to_vec();
        while let Some(id) = stack.pop() {
            if past.insert(id) {
                stack.extend_from_slice(by_id[&id].deps());
            }
        }
        past.contains(&genesis.id()).then_some(past)
    })
}

fn resolve_set(by_id: &HashMap<RecordId, &Record>, order: Vec<RecordId>) -> Run {
    let graph = Graph::new(by_id, &order);

    // A valid removal can void records that came earlier in the linear
    // order, so fold again until no new records get voided. The excluded set
    // only grows, so this terminates.
    let mut excluded = vec![false; order.len()];
    let mut kick_targets: HashMap<Actor, Vec<RecordId>> = HashMap::new();
    let mut revoke_targets: HashMap<Actor, Vec<RecordId>> = HashMap::new();
    let mut unban_targets: HashMap<Actor, Vec<RecordId>> = HashMap::new();
    let mut revoked_invites = HashSet::new();
    let mut earlier_passes: Vec<(BTreeSet<usize>, HashMap<Actor, usize>)> = Vec::new();
    loop {
        let pass = graph.fold(&excluded);
        for (targets, removals) in [
            (&mut kick_targets, pass.kick_targets),
            (&mut revoke_targets, pass.revoke_targets),
            (&mut unban_targets, pass.unban_targets),
        ] {
            for (target, removal) in removals {
                let ids = targets.entry(target).or_default();
                if !ids.contains(&removal) {
                    ids.push(removal);
                }
            }
        }
        revoked_invites.extend(pass.revoked_invites);
        let fresh: Vec<usize> = pass.voided.into_iter().filter(|i| !excluded[*i]).collect();
        if fresh.is_empty() {
            // Actor -> the last position where their history differs.
            let mut differs: HashMap<Actor, usize> = HashMap::new();
            let mut owner_unsettled = false;
            for (settled, _) in &earlier_passes {
                for &i in pass.settled.symmetric_difference(settled) {
                    let author = graph.records[i].author();
                    match graph.actions[i].as_ref().and_then(|a| a.subject(author)) {
                        Some(target) => {
                            let last = differs.entry(target).or_insert(i);
                            *last = (*last).max(i);
                        }
                        None => owner_unsettled = true,
                    }
                }
            }
            // Writes are full snapshots, so when every pass accepted the same
            // first kick of an actor and their history differs only before
            // it, it is the same in all passes from that kick on.
            let unsettled = differs
                .into_iter()
                .map(|(actor, last)| {
                    let kick = pass.first_kicks.get(&actor).copied().filter(|&kick| {
                        last < kick
                            && earlier_passes
                                .iter()
                                .all(|(_, kicks)| kicks.get(&actor) == Some(&kick))
                    });
                    (actor, kick.map(|kick| order[kick]))
                })
                .collect();
            let excluded = (0..order.len()).filter(|i| excluded[*i]).map(|i| order[i]).collect();
            let mut state = pass.state;
            drop_split_rotations(&mut state.secret_rotations, |id| by_id.get(id).copied());
            return Run {
                order,
                state,
                excluded,
                kick_targets,
                revoke_targets,
                unban_targets,
                revoked_invites,
                unsettled,
                owner_unsettled,
                writes: pass.writes,
                genesis: pass.genesis,
            };
        }
        earlier_passes.push((pass.settled, pass.first_kicks));
        for i in fresh {
            excluded[i] = true;
        }
    }
}

/// Topological order of the record graph; concurrent records go in ID order.
/// A record whose dependency chain isn't all in `by_id` never becomes ready,
/// so it is left out, in one linear pass however long the broken chain is.
fn linear_order(by_id: &HashMap<RecordId, &Record>) -> Vec<RecordId> {
    let mut pending_deps: HashMap<RecordId, usize> =
        by_id.values().map(|r| (r.id(), r.deps().len())).collect();
    let mut dependents: HashMap<RecordId, Vec<RecordId>> = HashMap::new();
    for record in by_id.values() {
        for dep in record.deps() {
            dependents.entry(*dep).or_default().push(record.id());
        }
    }

    let mut ready: BinaryHeap<Reverse<RecordId>> =
        pending_deps.iter().filter(|(_, count)| **count == 0).map(|(id, _)| Reverse(*id)).collect();
    let mut order = Vec::with_capacity(by_id.len());
    while let Some(Reverse(id)) = ready.pop() {
        order.push(id);
        for next in dependents.get(&id).into_iter().flatten() {
            let count = pending_deps.get_mut(next).expect("dependent is in the set");
            *count -= 1;
            if *count == 0 {
                ready.push(Reverse(*next));
            }
        }
    }
    order
}

/// The complete records laid out in linear order, indexed by position.
struct Graph<'a> {
    records: Vec<&'a Record>,
    actions: Vec<Option<Action>>,
    /// Positions of each record's deps.
    deps: Vec<Vec<usize>>,
    /// Positions of the records that list each record in their deps.
    children: Vec<Vec<usize>>,
    by_author: HashMap<Actor, Vec<usize>>,
    /// Invite -> positions of the joins naming it.
    joins: HashMap<RecordId, Vec<usize>>,
    /// What each accepted removal voids, worked out the first time a pass
    /// accepts it. Only removals need to know their ancestors, so a log full
    /// of posts costs no ancestry memory.
    /// Keyed by the record and, for an unban, the kick it lifted.
    voids: RefCell<HashMap<VoidsKey, Vec<usize>>>,
}

/// A removal's position and, for an unban, the kick it lifted.
type VoidsKey = (usize, Option<RecordId>);

struct Pass {
    state: State,
    voided: Vec<usize>,
    /// Positions of accepted records that write a role history: the
    /// genesis, grants, revokes, kicks, joins and unbans.
    settled: BTreeSet<usize>,
    /// Accepted kicks and revokes: (target, record).
    kick_targets: Vec<(Actor, RecordId)>,
    revoke_targets: Vec<(Actor, RecordId)>,
    /// Accepted unbans: (target, record).
    unban_targets: Vec<(Actor, RecordId)>,
    revoked_invites: Vec<RecordId>,
    /// Position of the first accepted kick of each kicked actor.
    first_kicks: HashMap<Actor, usize>,
    writes: HashMap<Actor, Vec<Write>>,
    genesis: Option<RecordId>,
}

impl<'a> Graph<'a> {
    fn new(by_id: &HashMap<RecordId, &'a Record>, order: &[RecordId]) -> Self {
        let position: HashMap<RecordId, usize> =
            order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        let records: Vec<&Record> = order.iter().map(|id| by_id[id]).collect();
        let deps: Vec<Vec<usize>> =
            records.iter().map(|r| r.deps().iter().map(|dep| position[dep]).collect()).collect();
        let mut by_author: HashMap<Actor, Vec<usize>> = HashMap::new();
        for (i, record) in records.iter().enumerate() {
            by_author.entry(record.author()).or_default().push(i);
        }
        let actions: Vec<Option<Action>> = records.iter().map(|r| Action::from_record(r)).collect();
        let mut joins: HashMap<RecordId, Vec<usize>> = HashMap::new();
        for (i, action) in actions.iter().enumerate() {
            // Only a join that depends on its invite can be accepted.
            if let Some(Action::Join { invite }) = action {
                if records[i].deps().contains(invite) {
                    joins.entry(*invite).or_default().push(i);
                }
            }
        }
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); records.len()];
        for (i, deps) in deps.iter().enumerate() {
            for &dep in deps {
                children[dep].push(i);
            }
        }
        Graph { records, actions, deps, children, by_author, joins, voids: RefCell::default() }
    }

    fn fold(&self, excluded: &[bool]) -> Pass {
        let mut pass = Pass {
            state: State::default(),
            voided: Vec::new(),
            settled: BTreeSet::new(),
            kick_targets: Vec::new(),
            revoke_targets: Vec::new(),
            unban_targets: Vec::new(),
            revoked_invites: Vec::new(),
            first_kicks: HashMap::new(),
            writes: HashMap::new(),
            genesis: None,
        };
        for (i, record) in self.records.iter().enumerate() {
            if excluded[i] {
                continue;
            }
            let Some(action) = &self.actions[i] else {
                continue;
            };
            let view = FoldView { state: &pass.state, graph: self, at: i };
            if !permitted(&view, record, action) {
                continue;
            }
            pass.state.accepted.insert(record.id());
            apply_invite(&mut pass.state, record, action);
            apply_channel(&mut pass.state, record, action);
            apply_age(&mut pass.state, record, action);
            apply_server(&mut pass.state, record, action);
            match action {
                Action::Post { .. } => {
                    pass.state.posts.push(record.id());
                    continue;
                }
                Action::Invite { .. }
                | Action::ChannelCreate { .. }
                | Action::ChannelEdit { .. }
                | Action::ChannelDelete { .. }
                | Action::ChannelTopic { .. }
                | Action::AgeClaim { .. }
                | Action::ServerEdit { .. }
                | Action::ServerIcon { .. }
                | Action::ServerDescription { .. }
                | Action::SecretRotation { .. }
                | Action::ServerAgeLimit { .. }
                | Action::ServerClose => continue,
                Action::RevokeInvite { invite } => {
                    pass.voided.extend(self.voids_of(i, pass.state.owner, None));
                    pass.revoked_invites.push(*invite);
                    continue;
                }
                Action::Genesis => pass.genesis = Some(record.id()),
                Action::Grant { .. } | Action::Join { .. } | Action::Leave { .. } => {}
                Action::Unban { target } => {
                    // The kick it lifts: still the key's current one here.
                    let lifted = pass.state.removed.get(target).copied();
                    pass.voided.extend(self.voids_of(i, pass.state.owner, lifted));
                    pass.unban_targets.push((*target, record.id()));
                }
                Action::Revoke { target, .. } => {
                    pass.voided.extend(self.voids_of(i, pass.state.owner, None));
                    pass.revoke_targets.push((*target, record.id()));
                }
                Action::Kick { target, .. } => {
                    pass.voided.extend(self.voids_of(i, pass.state.owner, None));
                    pass.kick_targets.push((*target, record.id()));
                    pass.first_kicks.entry(*target).or_insert(i);
                }
            }
            if let Some((target, write)) = apply(&mut pass.state, record, action) {
                pass.writes.entry(target).or_default().push(write);
            }
            pass.settled.insert(i);
        }
        pass
    }

    /// What the accepted removal, unban or revoke-invite at `removal` voids,
    /// of the records it hadn't seen: for a kick or an unban, all the target's
    /// records; for a revoke, the target's privileged ones; for a kick or a
    /// revoke, the joins through the target's invites (a removed
    /// moderator's links stop working); for a revoke-invite, the joins
    /// through that invite. Cached per record;
    /// what it voids is read from the record itself, so the cache key says
    /// everything.
    /// `owner`: the server's owner, whose sibling unbans an unban spares;
    /// `lifted`: for an unban, the kick it lifts.
    fn voids_of(&self, removal: usize, owner: Option<Actor>, lifted: Option<RecordId>) -> Vec<usize> {
        // `inviter`: whose invites stop admitting; `named`: one invite.
        let (own, privileged_only, inviter, named) = match &self.actions[removal] {
            Some(Action::Revoke { target, .. }) => {
                (self.by_author.get(target), true, Some(*target), None)
            }
            Some(Action::Kick { target, .. }) => {
                (self.by_author.get(target), false, Some(*target), None)
            }
            // GAP-29 RA-3: the key's records that didn't see the unban were
            // signed while kicked, or before the kick (voided by it already).
            // Unlike a kick, joins by others through its invites stay.
            Some(Action::Unban { target }) => (self.by_author.get(target), false, None, None),
            Some(Action::RevokeInvite { invite }) => (None, false, None, Some(*invite)),
            _ => return Vec::new(),
        };
        let mut voids = self.voids.borrow_mut();
        let voided = voids.entry((removal, lifted)).or_insert_with(|| {
            // Ancestors come earlier in the linear order.
            let mut seen = vec![false; removal];
            let mut stack = self.deps[removal].clone();
            while let Some(i) = stack.pop() {
                if !std::mem::replace(&mut seen[i], true) {
                    stack.extend_from_slice(&self.deps[i]);
                }
            }
            // Only the target's records concurrent with the removal: one that
            // descends from it was signed knowing it and is judged by state.
            // Descendants come later in the linear order.
            let mut below = vec![false; self.records.len()];
            let mut stack = self.children[removal].clone();
            while let Some(i) = stack.pop() {
                if !std::mem::replace(&mut below[i], true) {
                    stack.extend_from_slice(&self.children[i]);
                }
            }
            // GAP-29 RA-3: an unban spares the key's records that descend
            // from a sibling: another owner unban of the key that saw the
            // kick this one lifts and isn't one of its ancestors (a second
            // owner device's undo of the same kick). The sibling counts
            // whether or not it was accepted: when two such unbans race, the
            // one that loses was still the owner's undo, and K's records
            // after it were signed knowing it.
            let mut spared = vec![false; self.records.len()];
            if let Some(Action::Unban { target }) = &self.actions[removal] {
                let siblings = owner.and_then(|owner| self.by_author.get(&owner)).into_iter();
                let siblings = siblings.flatten().copied().filter(|&j| {
                    j != removal
                        && !seen.get(j).copied().unwrap_or(false)
                        && matches!(&self.actions[j], Some(Action::Unban { target: t }) if t == target)
                        && lifted.is_some_and(|kick| self.saw(j, kick))
                });
                let mut stack: Vec<usize> = siblings.collect();
                while let Some(i) = stack.pop() {
                    if !std::mem::replace(&mut spared[i], true) {
                        stack.extend_from_slice(&self.children[i]);
                    }
                }
            }
            let own = own.into_iter().flatten().copied().filter(|&i| {
                (!privileged_only || self.actions[i].as_ref().is_some_and(Action::is_privileged))
                    && !below[i]
                    && !spared[i]
            });
            // The removed actor's invites signed knowing the removal (after a
            // new grant) keep working.
            let invites: Vec<RecordId> = inviter
                .map(|inviter| self.invites_by(inviter))
                .into_iter()
                .flatten()
                .filter(|&i| !below[i])
                .map(|i| self.records[i].id())
                .chain(named)
                .collect();
            let joins =
                invites.iter().filter_map(|invite| self.joins.get(invite)).flatten().copied();
            let mut voided: Vec<usize> = own
                .chain(joins)
                .filter(|&i| i != removal && !seen.get(i).copied().unwrap_or(false))
                .collect();
            voided.sort_unstable();
            voided.dedup();
            voided
        });
        voided.clone()
    }

    /// Whether the record `ancestor` is a causal ancestor of the record at
    /// position `at`; ancestors come earlier in the linear order.
    fn saw(&self, at: usize, ancestor: RecordId) -> bool {
        let mut seen = vec![false; at];
        let mut stack = self.deps[at].clone();
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            if self.records[i].id() == ancestor {
                return true;
            }
            stack.extend_from_slice(&self.deps[i]);
        }
        false
    }

    /// Positions of the invites `author` signed.
    fn invites_by(&self, author: Actor) -> Vec<usize> {
        let mine = self.by_author.get(&author).into_iter().flatten();
        mine.filter(|&&i| matches!(self.actions[i], Some(Action::Invite { .. }))).copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pictographic_table_is_sorted_and_disjoint() {
        for (lo, hi) in EXTENDED_PICTOGRAPHIC {
            assert!(lo <= hi, "{lo:X}..{hi:X}");
        }
        for pair in EXTENDED_PICTOGRAPHIC.windows(2) {
            assert!(pair[0].1 < pair[1].0, "{:X?} then {:X?}", pair[0], pair[1]);
        }
        assert!(!is_extended_pictographic('\u{1F3FD}'), "skin tones aren't pictographic");
        assert!(!is_extended_pictographic('a') && !is_extended_pictographic('\u{FE0F}'));
    }
}
