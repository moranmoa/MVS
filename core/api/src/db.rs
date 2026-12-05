//! Local SQLite store: records, the servers I'm in, settings, and the
//! profile (encrypted with the identity's storage key).

use std::cell::Cell;
use std::path::Path;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand_core::{OsRng, RngCore};
use records::{PublicKey, Record, RecordId, ServerId, Stub};
use rusqlite::{params, Connection, OptionalExtension};
use zeroize::Zeroizing;

use crate::types::{CoreError, ErrorCode, SendState};

const SCHEMA: &str = "
PRAGMA secure_delete = ON;
CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS records (
    id BLOB PRIMARY KEY,
    server BLOB NOT NULL,
    bytes BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS records_server ON records (server);
CREATE TABLE IF NOT EXISTS stubs (
    id BLOB PRIMARY KEY,
    server BLOB NOT NULL,
    bytes BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS stubs_server ON stubs (server);
CREATE TABLE IF NOT EXISTS send_states (id BLOB PRIMARY KEY, state TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS servers (id BLOB PRIMARY KEY, joined_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS blocked (user BLOB PRIMARY KEY);
CREATE TABLE IF NOT EXISTS invite_publications (
    invite BLOB PRIMARY KEY,
    server BLOB NOT NULL,
    bytes BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS invite_publications_server ON invite_publications (server);
";

const PROFILE_KEY: &str = "profile";
const PROFILE_AD: &[u8] = b"mvs/api/profile/v1";
const SECRET_AD: &[u8] = b"mvs/api/server-secret/v1";
const INVITE_KEY_AD: &[u8] = b"mvs/api/invite-key/v1";

fn secret_key(server: ServerId) -> String {
    format!("server-secret/{}", hex::encode(server.as_bytes()))
}

/// T17: the sync secret a rotation replaced, kept until a time.
fn previous_secret_key(server: ServerId) -> String {
    format!("server-secret-previous/{}", hex::encode(server.as_bytes()))
}

const PREVIOUS_SECRET_AD: &[u8] = b"mvs/api/server-secret-previous/v1";
/// One kept entry: until (8) ‖ R (32) ‖ secret (32).
const KEPT_LEN: usize = 8 + 32 + 32;

/// T17: a replaced sync secret, kept until a time (ms).
pub(crate) use crate::ports::PreviousSecret as KeptSecret;

/// T8-02: a short link's invite key k, per invite (S4: sealed like the
/// server secret).
fn invite_key_key(server: ServerId, invite: RecordId) -> String {
    format!("{}{}", invite_key_prefix(server), hex::encode(invite.as_bytes()))
}

fn invite_key_prefix(server: ServerId) -> String {
    format!("invite-key/{}/", hex::encode(server.as_bytes()))
}

fn closed_key(server: ServerId) -> String {
    format!("closed-at/{}", hex::encode(server.as_bytes()))
}

fn leave_key(server: ServerId) -> String {
    format!("leave-outbox/{}", hex::encode(server.as_bytes()))
}
const NONCE_LEN: usize = 24;

/// Durability classes (TL on the WAL PR). A file database runs WAL with
/// `synchronous = NORMAL`: a commit is an append, fsynced at the next
/// checkpoint, so a power cut may lose the last commits but never
/// consistency. That is fine for what the network gives back (fetched
/// records, presence, caches). What only this device has, or what a
/// publish refers to, is written durably (`FULL`: the WAL is fsynced at the
/// commit, and with it every earlier `NORMAL` frame) before anything depends
/// on it:
/// - durable: server secrets and kept previous secrets, the profile, the
///   leave outbox, `add_server`, my own records (`put_own_record`,
///   `put_records` for my key rotations, a durable batch);
/// - `NORMAL`: other members' records, prunes, kv caches and markers.
pub(crate) struct Db {
    conn: Connection,
    /// A file, not memory: WAL and the durable switch apply.
    file: bool,
    /// Inside `begin`..`end`: whether that batch commits durably.
    batch_durable: Cell<Option<bool>>,
    /// SL on #715: a prune or purge deleted data whose old bytes still sit
    /// in `-wal` frames (`secure_delete` only clears the main file once
    /// checkpointed): `scrub` checkpoints and truncates the WAL.
    scrub_pending: Cell<bool>,
}

fn internal(_: impl std::fmt::Debug) -> CoreError {
    // Storage errors may name paths; the UI only learns the code.
    CoreError::new(ErrorCode::Internal)
}

impl Db {
    pub fn open(path: Option<&Path>) -> Result<Db, CoreError> {
        let conn = match path {
            Some(path) => Connection::open(path),
            None => Connection::open_in_memory(),
        }
        .map_err(internal)?;
        if path.is_some() {
            // Latency (join/key, devops A/B on test relay a): with SQLite's
            // defaults (a rollback journal, `synchronous = FULL`) every
            // autocommit write pays several fsyncs, all under the core lock:
            // seconds per join or sync round on a busy disk. WAL with
            // `NORMAL`, as sync's store already uses: one append per commit
            // and fsyncs only at checkpoints. A power cut may lose the last
            // commits fetched from the network, never consistency; what only
            // this device has is written durably (see `Db`). Sign-out
            // checkpoints the WAL (`wipe`) and deletes `-wal`/`-shm` with the
            // file (`finish_sign_out`).
            conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;").map_err(internal)?;
        }
        conn.execute_batch(SCHEMA).map_err(internal)?;
        Ok(Db { conn, file: path.is_some(), batch_durable: Cell::new(None), scrub_pending: Cell::new(false) })
    }

    /// Runs `write` with the WAL fsynced at its commit(s). SQLite refuses to
    /// change `synchronous` inside a transaction, so within a batch the
    /// batch decides, and it must have begun durable.
    fn durably<T>(&self, write: impl FnOnce() -> Result<T, CoreError>) -> Result<T, CoreError> {
        debug_assert_ne!(self.batch_durable.get(), Some(false), "a durable write inside a NORMAL batch");
        self.durably_unless_fetched(write)
    }

    /// `durably`, but inside a `NORMAL` batch it is that batch's: the only
    /// one is sync's ingest of fetched records, and one of mine there (from
    /// my other device, or my own echo) is on the network already.
    fn durably_unless_fetched<T>(&self, write: impl FnOnce() -> Result<T, CoreError>) -> Result<T, CoreError> {
        if !self.file || self.batch_durable.get().is_some() {
            return write();
        }
        self.conn.execute_batch("PRAGMA synchronous = FULL").map_err(internal)?;
        let out = write();
        let back = self.conn.execute_batch("PRAGMA synchronous = NORMAL").map_err(internal);
        let out = out?;
        back?;
        Ok(out)
    }

    /// Starts a batch: every write until `end` commits as one transaction,
    /// one WAL append instead of one per write. `durable` if any write in it
    /// is durable.
    pub fn begin(&self, durable: bool) -> Result<(), CoreError> {
        if self.batch_durable.get().is_some() {
            return Err(internal("nested batch"));
        }
        if durable && self.file {
            self.conn.execute_batch("PRAGMA synchronous = FULL").map_err(internal)?;
        }
        if let Err(e) = self.conn.execute_batch("BEGIN") {
            if durable && self.file {
                let _ = self.conn.execute_batch("PRAGMA synchronous = NORMAL");
            }
            return Err(internal(e));
        }
        self.batch_durable.set(Some(durable));
        Ok(())
    }

    /// Ends a batch: commits it, or rolls it back when `commit` is false
    /// (a write in it failed).
    pub fn end(&self, commit: bool) -> Result<(), CoreError> {
        let Some(durable) = self.batch_durable.take() else {
            return Err(internal("no batch"));
        };
        let done = self.conn.execute_batch(if commit { "COMMIT" } else { "ROLLBACK" }).map_err(internal);
        if done.is_err() && !self.conn.is_autocommit() {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
        if durable && self.file {
            self.conn.execute_batch("PRAGMA synchronous = NORMAL").map_err(internal)?;
        }
        done
    }

    /// `PRAGMA wal_checkpoint(TRUNCATE)`: every WAL frame copied into the
    /// main file (where `secure_delete` has zeroed what was deleted) and
    /// `-wal` cut to nothing. A busy checkpoint (a reader in the way) is no
    /// SQLite error, only its `busy` column: false then.
    fn checkpoint(&self) -> Result<bool, CoreError> {
        let (busy, frames, copied): (i64, i64, i64) = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(internal)?;
        // TL on #715: counts only.
        tracing::debug!(target: "mvs::db", busy, frames, copied, "WAL checkpoint (truncate)");
        Ok(busy == 0)
    }

    /// After a command or sync round (`Core::run`): if it pruned or purged,
    /// the WAL's copies of what went are checkpointed away. At most once per
    /// command or round; outside a batch only. A busy checkpoint stays
    /// pending for the next one.
    pub fn scrub(&self) -> Result<(), CoreError> {
        if !self.scrub_pending.get() || self.batch_durable.get().is_some() {
            return Ok(());
        }
        if !self.file || self.checkpoint()? {
            self.scrub_pending.set(false);
        }
        Ok(())
    }

    /// `f` in one transaction, or inside the open batch.
    fn atomically(&self, f: impl FnOnce() -> Result<(), CoreError>) -> Result<(), CoreError> {
        if self.batch_durable.get().is_some() {
            return f();
        }
        let tx = self.conn.unchecked_transaction().map_err(internal)?;
        f()?;
        tx.commit().map_err(internal)
    }

    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>, CoreError> {
        self.conn
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |row| row.get(0))
            .optional()
            .map_err(internal)
    }

    pub fn set(&self, key: &str, value: &[u8]) -> Result<(), CoreError> {
        self.conn
            .execute("INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)", params![key, value])
            .map(drop)
            .map_err(internal)
    }

    pub fn delete(&self, key: &str) -> Result<(), CoreError> {
        self.conn.execute("DELETE FROM kv WHERE key = ?1", [key]).map(drop).map_err(internal)
    }

    /// Sign-out: every row of every table, then `VACUUM` so the freed pages
    /// (profile, secrets, records) don't linger in the file. The file
    /// itself is deleted at the next start (`finish_sign_out`).
    pub fn wipe(&self) -> Result<(), CoreError> {
        let tables: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
                .map_err(internal)?;
            let rows = stmt.query_map([], |row| row.get(0)).map_err(internal)?;
            rows.collect::<Result<_, _>>().map_err(internal)?
        };
        for table in tables {
            // Names from sqlite_master, quoted: never user input.
            self.conn.execute(&format!("DELETE FROM \"{}\"", table.replace('"', "\"\"")), []).map_err(internal)?;
        }
        // In WAL mode the deleted pages also sit in `-wal` until a
        // checkpoint: copy them back and truncate it to nothing.
        self.conn.execute_batch("VACUUM;").map_err(internal)?;
        // SL on #715: busy is a column, not an error.
        if self.file && !self.checkpoint()? {
            return Err(internal("WAL checkpoint busy at sign-out"));
        }
        self.scrub_pending.set(false);
        Ok(())
    }

    /// The profile JSON, sealed with XChaCha20-Poly1305 under the storage
    /// key: it holds the birth date, which never leaves the device.
    pub fn save_profile(&self, key: &[u8; 32], json: &[u8]) -> Result<(), CoreError> {
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce);
        let sealed = XChaCha20Poly1305::new(key.into())
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: json, aad: PROFILE_AD })
            .map_err(internal)?;
        self.durably(|| self.set(PROFILE_KEY, &[nonce.as_slice(), &sealed].concat()))
    }

    pub fn load_profile(&self, key: &[u8; 32]) -> Result<Option<Vec<u8>>, CoreError> {
        let Some(blob) = self.get(PROFILE_KEY)? else { return Ok(None) };
        if blob.len() < NONCE_LEN {
            return Err(internal("short profile"));
        }
        let (nonce, sealed) = blob.split_at(NONCE_LEN);
        XChaCha20Poly1305::new(key.into())
            .decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad: PROFILE_AD })
            .map(Some)
            .map_err(internal)
    }

    /// A server's sync secret (GAP-4), sealed like the profile under the
    /// storage key, bound to the server by the AD. A bearer credential: it
    /// never leaves this table except into an invite link the user copies.
    pub fn save_server_secret(
        &self,
        key: &[u8; 32],
        server: ServerId,
        secret: &[u8; 32],
    ) -> Result<(), CoreError> {
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce);
        let aad = [SECRET_AD, server.as_bytes().as_slice()].concat();
        let sealed = XChaCha20Poly1305::new(key.into())
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: secret, aad: &aad })
            .map_err(internal)?;
        self.durably(|| self.set(&secret_key(server), &[nonce.as_slice(), &sealed].concat()))
    }

    pub fn load_server_secret(
        &self,
        key: &[u8; 32],
        server: ServerId,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, CoreError> {
        let Some(blob) = self.get(&secret_key(server))? else { return Ok(None) };
        if blob.len() < NONCE_LEN {
            return Err(internal("short secret"));
        }
        let (nonce, sealed) = blob.split_at(NONCE_LEN);
        let aad = [SECRET_AD, server.as_bytes().as_slice()].concat();
        let plain = Zeroizing::new(
            XChaCha20Poly1305::new(key.into())
                .decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad: &aad })
                .map_err(internal)?,
        );
        let secret: [u8; 32] = plain.as_slice().try_into().map_err(|_| internal("secret size"))?;
        Ok(Some(Zeroizing::new(secret)))
    }

    /// T17 (Security Lead T17-W1, Tech Lead on #609): every secret a
    /// rotation replaced that is still within its keep, for reading the old
    /// secrets' frozen prefixes. Adds `secret` until `until_ms`, drops the
    /// entries whose time has passed at `now_ms`, and seals the list as one,
    /// bound to the server by the AD. Entry: `until u64 LE` ‖ the rotation
    /// record that replaced it (`R`, for sync's frozen prefix) ‖ secret.
    pub fn save_previous_server_secret(
        &self,
        key: &[u8; 32],
        server: ServerId,
        secret: &[u8; 32],
        replaced_by: RecordId,
        until_ms: u64,
        now_ms: u64,
    ) -> Result<(), CoreError> {
        let mut kept = self.load_previous_server_secrets(key, server)?;
        kept.retain(|p| p.until_ms > now_ms);
        kept.push(KeptSecret { secret: Zeroizing::new(*secret), replaced_by, until_ms });
        let mut plain = Zeroizing::new(Vec::with_capacity(kept.len() * KEPT_LEN));
        for p in &kept {
            plain.extend_from_slice(&p.until_ms.to_le_bytes());
            plain.extend_from_slice(p.replaced_by.as_bytes());
            plain.extend_from_slice(p.secret.as_ref());
        }
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce);
        let aad = [PREVIOUS_SECRET_AD, server.as_bytes().as_slice()].concat();
        let sealed = XChaCha20Poly1305::new(key.into())
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain.as_slice(), aad: &aad })
            .map_err(internal)?;
        self.durably(|| self.set(&previous_secret_key(server), &[nonce.as_slice(), &sealed].concat()))
    }

    /// The kept previous secrets, oldest first, each with until when
    /// (expired or not: the caller compares with its clock). Read by sync's
    /// frozen-prefix step (T17 S3/S4, next).
    pub fn load_previous_server_secrets(
        &self,
        key: &[u8; 32],
        server: ServerId,
    ) -> Result<Vec<KeptSecret>, CoreError> {
        let Some(blob) = self.get(&previous_secret_key(server))? else { return Ok(Vec::new()) };
        if blob.len() < NONCE_LEN {
            return Err(internal("short previous secrets"));
        }
        let (nonce, sealed) = blob.split_at(NONCE_LEN);
        let aad = [PREVIOUS_SECRET_AD, server.as_bytes().as_slice()].concat();
        let plain = Zeroizing::new(
            XChaCha20Poly1305::new(key.into())
                .decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad: &aad })
                .map_err(internal)?,
        );
        if plain.len() % KEPT_LEN != 0 {
            return Err(internal("previous secrets size"));
        }
        Ok(plain
            .chunks_exact(KEPT_LEN)
            .map(|entry| {
                let (until, rest) = entry.split_at(8);
                let (replaced_by, secret) = rest.split_at(32);
                KeptSecret {
                    until_ms: u64::from_le_bytes(until.try_into().expect("8 bytes")),
                    replaced_by: RecordId::from_bytes(replaced_by.try_into().expect("32 bytes")),
                    secret: Zeroizing::new(secret.try_into().expect("32 bytes")),
                }
            })
            .collect())
    }

    /// T8-02 (S4): a short link's invite key, sealed with the identity's
    /// storage key, bound to its server and invite.
    pub fn save_invite_key(
        &self,
        key: &[u8; 32],
        server: ServerId,
        invite: RecordId,
        k: &[u8; 16],
    ) -> Result<(), CoreError> {
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce);
        let aad = [INVITE_KEY_AD, server.as_bytes().as_slice(), invite.as_bytes().as_slice()].concat();
        let sealed = XChaCha20Poly1305::new(key.into())
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: k, aad: &aad })
            .map_err(internal)?;
        self.set(&invite_key_key(server, invite), &[nonce.as_slice(), &sealed].concat())
    }

    pub fn load_invite_key(
        &self,
        key: &[u8; 32],
        server: ServerId,
        invite: RecordId,
    ) -> Result<Option<Zeroizing<[u8; 16]>>, CoreError> {
        let Some(blob) = self.get(&invite_key_key(server, invite))? else { return Ok(None) };
        if blob.len() < NONCE_LEN {
            return Err(internal("short invite key"));
        }
        let (nonce, sealed) = blob.split_at(NONCE_LEN);
        let aad = [INVITE_KEY_AD, server.as_bytes().as_slice(), invite.as_bytes().as_slice()].concat();
        let plain = Zeroizing::new(
            XChaCha20Poly1305::new(key.into())
                .decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad: &aad })
                .map_err(internal)?,
        );
        let k: [u8; 16] = plain.as_slice().try_into().map_err(|_| internal("invite key size"))?;
        Ok(Some(Zeroizing::new(k)))
    }

    /// T8-02: a verified invite publication we serve while its invite is
    /// live. First wins: false if that invite already has one.
    pub fn put_invite_publication(
        &self,
        server: ServerId,
        invite: RecordId,
        bytes: &[u8],
    ) -> Result<bool, CoreError> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO invite_publications (invite, server, bytes) VALUES (?1, ?2, ?3)",
                params![invite.as_bytes().as_slice(), server.as_bytes().as_slice(), bytes],
            )
            .map(|changed| changed == 1)
            .map_err(internal)
    }

    pub fn invite_publications(&self, server: ServerId) -> Result<Vec<(RecordId, Vec<u8>)>, CoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT invite, bytes FROM invite_publications WHERE server = ?1")
            .map_err(internal)?;
        let rows = stmt
            .query_map([server.as_bytes().as_slice()], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(internal)?;
        let mut out = Vec::new();
        for row in rows {
            let (invite, bytes) = row.map_err(internal)?;
            let invite: [u8; 32] = invite.try_into().map_err(|_| internal("invite id size"))?;
            out.push((RecordId::from_bytes(invite), bytes));
        }
        Ok(out)
    }

    /// The invite died: its publication and key go (S1).
    pub fn delete_invite(&self, server: ServerId, invite: RecordId) -> Result<(), CoreError> {
        self.conn
            .execute("DELETE FROM invite_publications WHERE invite = ?1", [invite.as_bytes().as_slice()])
            .map_err(internal)?;
        self.conn
            .execute("DELETE FROM kv WHERE key = ?1", [invite_key_key(server, invite)])
            .map(drop)
            .map_err(internal)
    }

    pub fn put_record(&self, record: &Record) -> Result<(), CoreError> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO records (id, server, bytes) VALUES (?1, ?2, ?3)",
                params![
                    record.id().as_bytes().as_slice(),
                    record.server().as_bytes().as_slice(),
                    record.encode()
                ],
            )
            .map(drop)
            .map_err(internal)
    }

    /// A record I signed, durably: it is published right after.
    pub fn put_own_record(&self, record: &Record) -> Result<(), CoreError> {
        self.durably_unless_fetched(|| self.put_record(record))
    }

    /// My own `records` (a key rotation's parts), all or none, durably.
    pub fn put_records(&self, records: &[Record]) -> Result<(), CoreError> {
        self.durably(|| {
            self.atomically(|| {
                for record in records {
                    self.put_record(record)?;
                }
                Ok(())
            })
        })
    }

    pub fn records(&self, server: ServerId) -> Result<Vec<Record>, CoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT bytes FROM records WHERE server = ?1 ORDER BY rowid")
            .map_err(internal)?;
        let rows = stmt
            .query_map([server.as_bytes().as_slice()], |row| row.get::<_, Vec<u8>>(0))
            .map_err(internal)?;
        let mut out = Vec::new();
        for bytes in rows {
            // Stored records were verified on the way in; re-verify anyway.
            out.push(Record::decode(&bytes.map_err(internal)?).map_err(internal)?);
        }
        Ok(out)
    }

    /// Replaces a stored record by its stub (B6-p), in one transaction. With
    /// `secure_delete` on, the record's bytes are overwritten in the main
    /// file, not left in free pages; their copies in `-wal` frames go at the
    /// `scrub` after this command or round (SL on #715).
    pub fn prune_record(&self, stub: &Stub) -> Result<(), CoreError> {
        self.scrub_pending.set(true);
        self.atomically(|| self.prune_record_now(stub))
    }

    fn prune_record_now(&self, stub: &Stub) -> Result<(), CoreError> {
        self.conn
            .execute("DELETE FROM records WHERE id = ?1", [stub.id().as_bytes().as_slice()])
            .map_err(internal)?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO stubs (id, server, bytes) VALUES (?1, ?2, ?3)",
                params![
                    stub.id().as_bytes().as_slice(),
                    stub.server().as_bytes().as_slice(),
                    stub.encode()
                ],
            )
            .map_err(internal)?;
        Ok(())
    }

    /// B6: the last known send state of a record written here.
    pub fn send_state(&self, id: RecordId) -> Result<Option<SendState>, CoreError> {
        let state: Option<String> = self
            .conn
            .query_row(
                "SELECT state FROM send_states WHERE id = ?1",
                [id.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        Ok(state.and_then(|s| serde_json::from_value(serde_json::Value::String(s)).ok()))
    }

    pub fn set_send_state(&self, id: RecordId, state: SendState) -> Result<(), CoreError> {
        let text = serde_json::to_value(state).map_err(internal)?;
        self.conn
            .execute(
                "INSERT OR REPLACE INTO send_states (id, state) VALUES (?1, ?2)",
                params![id.as_bytes().as_slice(), text.as_str().unwrap_or_default()],
            )
            .map(drop)
            .map_err(internal)
    }
    pub fn stubs(&self, server: ServerId) -> Result<Vec<Stub>, CoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT bytes FROM stubs WHERE server = ?1 ORDER BY rowid")
            .map_err(internal)?;
        let rows = stmt
            .query_map([server.as_bytes().as_slice()], |row| row.get::<_, Vec<u8>>(0))
            .map_err(internal)?;
        let mut out = Vec::new();
        for bytes in rows {
            out.push(Stub::decode(&bytes.map_err(internal)?).map_err(internal)?);
        }
        Ok(out)
    }

    /// When this device added `server` (ms).
    pub fn joined_at(&self, server: ServerId) -> Result<Option<u64>, CoreError> {
        self.conn
            .query_row(
                "SELECT joined_at FROM servers WHERE id = ?1",
                [server.as_bytes().as_slice()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map(|at| at.map(|at| at as u64))
            .map_err(internal)
    }

    pub fn add_server(&self, server: ServerId, joined_at: u64) -> Result<(), CoreError> {
        self.durably(|| {
            self.conn
                .execute(
                    "INSERT OR IGNORE INTO servers (id, joined_at) VALUES (?1, ?2)",
                    params![server.as_bytes().as_slice(), joined_at as i64],
                )
                .map(drop)
                .map_err(internal)
        })
    }

    /// Server lifecycle (#229, the security lead's rule 5): everything this
    /// device holds for `server`, in one transaction: its records, stubs and
    /// their send states, its sealed sync secret, and its row. "Removed from
    /// your devices", not erased: other members keep their copies.
    ///
    /// `keep`: records that stay (a closed server's genesis and close, kept
    /// forever so the server reads as closed, not unknown).
    ///
    /// `keep_secret`: a leave whose `Leave` is still in the outbox keeps the
    /// sync secret until it is delivered.
    pub fn purge_server(
        &mut self,
        server: ServerId,
        keep: &[RecordId],
        keep_secret: bool,
    ) -> Result<(), CoreError> {
        let id = server.as_bytes().as_slice();
        let kept: Vec<Vec<u8>> = {
            let mut stmt = self
                .conn
                .prepare("SELECT bytes FROM records WHERE id = ?1 AND server = ?2")
                .map_err(internal)?;
            let mut kept = Vec::new();
            for record in keep {
                let bytes: Option<Vec<u8>> = stmt
                    .query_row(params![record.as_bytes().as_slice(), id], |row| row.get(0))
                    .optional()
                    .map_err(internal)?;
                kept.extend(bytes.map(|b| [record.as_bytes().as_slice(), &b].concat()));
            }
            kept
        };
        self.scrub_pending.set(true);
        let tx = self.conn.transaction().map_err(internal)?;
        for sql in [
            "DELETE FROM send_states WHERE id IN (SELECT id FROM records WHERE server = ?1)",
            "DELETE FROM records WHERE server = ?1",
            "DELETE FROM stubs WHERE server = ?1",
            "DELETE FROM servers WHERE id = ?1",
            // T8-02: its invite publications (S1: nothing left to serve).
            "DELETE FROM invite_publications WHERE server = ?1",
        ] {
            tx.execute(sql, [id]).map_err(internal)?;
        }
        // T8-02 (S4): and its short-link keys.
        let prefix = invite_key_prefix(server);
        tx.execute("DELETE FROM kv WHERE substr(key, 1, ?2) = ?1", params![prefix, prefix.len() as i64])
            .map_err(internal)?;
        for row in &kept {
            let (record, bytes) = row.split_at(32);
            tx.execute(
                "INSERT INTO records (id, server, bytes) VALUES (?1, ?2, ?3)",
                params![record, id, bytes],
            )
            .map_err(internal)?;
        }
        if !keep_secret {
            tx.execute("DELETE FROM kv WHERE key = ?1", [secret_key(server)]).map_err(internal)?;
        }
        tx.commit().map_err(internal)
    }

    /// Server lifecycle: `server` was closed (read or mine) at `at` (when
    /// we received it). A tombstone kept forever: an old invite or a stale
    /// peer then reads as "closed", and its sync secret is gone.
    pub fn mark_closed(&self, server: ServerId, at: u64) -> Result<(), CoreError> {
        self.scrub_pending.set(true);
        self.delete(&secret_key(server))?;
        self.set(&closed_key(server), &at.to_le_bytes())
    }

    /// GAP-27: whether `server`'s sync secret row exists, whether or not it
    /// decrypts (the reconcile keeps a row it can't open).
    pub fn has_server_secret(&self, server: ServerId) -> Result<bool, CoreError> {
        Ok(self.get(&secret_key(server))?.is_some())
    }

    /// When `server`'s close was received, if it was.
    pub fn closed_at(&self, server: ServerId) -> Result<Option<u64>, CoreError> {
        Ok(self
            .get(&closed_key(server))?
            .and_then(|v| Some(u64::from_le_bytes(v.try_into().ok()?))))
    }

    /// The leave outbox (#261, both leads): my signed `Leave` for `server`,
    /// kept across the purge and restarts until a member has it.
    pub fn set_leave(&self, server: ServerId, leave: &Record) -> Result<(), CoreError> {
        self.durably(|| self.set(&leave_key(server), &leave.encode()))
    }

    /// Every `Leave` in the outbox.
    pub fn leaves(&self) -> Result<Vec<(ServerId, Record)>, CoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT key, value FROM kv WHERE key LIKE 'leave-outbox/%'")
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)))
            .map_err(internal)?;
        let mut out = Vec::new();
        for row in rows {
            let (key, bytes) = row.map_err(internal)?;
            let hex = key.trim_start_matches("leave-outbox/");
            let Some(server) = hex::decode(hex).ok().and_then(|b| <[u8; 32]>::try_from(b).ok())
            else {
                continue;
            };
            if let Ok(record) = Record::decode(&bytes) {
                out.push((ServerId::from_bytes(server), record));
            }
        }
        Ok(out)
    }

    /// The `Leave` is delivered (or a kick won): it and the server's sync
    /// secret go.
    pub fn drop_leave(&self, server: ServerId) -> Result<(), CoreError> {
        self.delete(&leave_key(server))?;
        self.delete(&secret_key(server))
    }

    /// Closed servers still listed (within their 30 days), with when their
    /// close was received.
    pub fn closed_servers(&self) -> Result<Vec<(ServerId, u64)>, CoreError> {
        let mut out = Vec::new();
        for server in self.servers()? {
            if let Some(at) = self.closed_at(server)? {
                out.push((server, at));
            }
        }
        Ok(out)
    }

    /// Also purges the server's invite publications and short-link keys.
    pub fn remove_server(&self, server: ServerId) -> Result<(), CoreError> {
        self.scrub_pending.set(true);
        self.conn
            .execute("DELETE FROM servers WHERE id = ?1", [server.as_bytes().as_slice()])
            .map_err(internal)?;
        self.conn
            .execute("DELETE FROM invite_publications WHERE server = ?1", [server.as_bytes().as_slice()])
            .map_err(internal)?;
        let prefix = invite_key_prefix(server);
        self.conn
            .execute("DELETE FROM kv WHERE substr(key, 1, ?2) = ?1", params![prefix, prefix.len() as i64])
            .map(drop)
            .map_err(internal)
    }

    /// Servers I'm in, oldest first.
    pub fn servers(&self) -> Result<Vec<ServerId>, CoreError> {
        let mut stmt =
            self.conn.prepare("SELECT id FROM servers ORDER BY joined_at, id").map_err(internal)?;
        let rows = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0)).map_err(internal)?;
        let mut out = Vec::new();
        for id in rows {
            let bytes: [u8; 32] = id.map_err(internal)?.try_into().map_err(internal)?;
            out.push(ServerId::from_bytes(bytes));
        }
        Ok(out)
    }

    pub fn has_server(&self, server: ServerId) -> Result<bool, CoreError> {
        Ok(self.servers()?.contains(&server))
    }

    pub fn is_blocked(&self, user: &PublicKey) -> Result<bool, CoreError> {
        self.conn
            .query_row(
                "SELECT 1 FROM blocked WHERE user = ?1",
                [user.as_bytes().as_slice()],
                |_| Ok(()),
            )
            .optional()
            .map(|found| found.is_some())
            .map_err(internal)
    }

    /// G-47: sets the block; returns whether anything changed.
    pub fn set_block(&self, user: &PublicKey, blocked: bool) -> Result<bool, CoreError> {
        let key = user.as_bytes().as_slice();
        let sql = if blocked {
            "INSERT OR IGNORE INTO blocked (user) VALUES (?1)"
        } else {
            "DELETE FROM blocked WHERE user = ?1"
        };
        self.conn.execute(sql, [key]).map(|n| n > 0).map_err(internal)
    }

    /// G-47: everyone I blocked, by key.
    pub fn blocked_users(&self) -> Result<Vec<PublicKey>, CoreError> {
        let mut stmt = self.conn.prepare("SELECT user FROM blocked ORDER BY user").map_err(internal)?;
        let rows = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0)).map_err(internal)?;
        let mut out = Vec::new();
        for user in rows {
            let bytes: [u8; 32] = user.map_err(internal)?.try_into().map_err(internal)?;
            out.push(PublicKey::from_bytes(bytes));
        }
        Ok(out)
    }

    pub fn size_bytes(&self) -> Result<u64, CoreError> {
        let pages: i64 =
            self.conn.query_row("PRAGMA page_count", [], |row| row.get(0)).map_err(internal)?;
        let size: i64 =
            self.conn.query_row("PRAGMA page_size", [], |row| row.get(0)).map_err(internal)?;
        Ok((pages * size) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use authority::Action;
    use records::SigningKey;

    /// GAP-27 (SL 6): the reconcile keeps a server whose sync secret row
    /// exists even when it won't decrypt: never judged by what decrypts.
    #[test]
    fn a_secret_row_that_wont_decrypt_still_counts_as_held() {
        let db = Db::open(None).unwrap();
        let server = ServerId::from_bytes([3; 32]);
        assert!(!db.has_server_secret(server).unwrap());
        db.save_server_secret(&[1; 32], server, &[9; 32]).unwrap();
        db.set(&secret_key(server), &[0u8; 40]).unwrap();
        assert!(db.load_server_secret(&[1; 32], server).is_err(), "it doesn't decrypt");
        assert!(db.has_server_secret(server).unwrap(), "but it is held");
    }

    /// Latency: a file database writes ahead (WAL, `synchronous = NORMAL`);
    /// one in memory has nothing to sync.
    #[test]
    fn a_file_database_writes_ahead() {
        let dir = std::env::temp_dir().join(format!("mvs-db-wal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(Some(&dir.join("core.db"))).unwrap();
        let mode: String = db.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let sync: i64 = db.conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        assert_eq!((mode.as_str(), sync), ("wal", 1), "WAL with NORMAL (1)");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sign-out's wipe leaves nothing readable in the file or in `-wal`
    /// (truncated to nothing by the checkpoint).
    #[test]
    fn a_wipe_leaves_nothing_in_the_file_or_its_wal() {
        let dir = std::env::temp_dir().join(format!("mvs-db-wipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("core.db");
        let db = Db::open(Some(&path)).unwrap();
        let marker = b"plaintext-that-must-go-0123456789";
        for i in 0..50 {
            db.set(&format!("k{i}"), marker).unwrap();
        }
        db.wipe().unwrap();
        let wal = dir.join("core.db-wal");
        assert_eq!(std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0), 0, "the WAL holds pages");
        let file = std::fs::read(&path).unwrap();
        assert!(!file.windows(marker.len()).any(|w| w == marker), "the file holds a wiped value");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Existing users (TL on the WAL PR): a core.db written by an earlier
    /// version, with SQLite's rollback journal, opens in WAL with its data.
    #[test]
    fn an_old_rollback_journal_database_opens_in_wal_with_its_data() {
        let dir = std::env::temp_dir().join(format!("mvs-db-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("core.db");
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch("PRAGMA journal_mode = DELETE;").unwrap();
            old.execute_batch(SCHEMA).unwrap();
            old.execute("INSERT INTO kv (key, value) VALUES ('kept', x'2a')", []).unwrap();
            let mode: String = old.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
            assert_eq!(mode, "delete");
        }
        let db = Db::open(Some(&path)).unwrap();
        let mode: String = db.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(db.get("kept").unwrap(), Some(vec![42]));
        db.set("new", b"x").unwrap();
        drop(db);
        // And again, as the next start sees it: still WAL, both values.
        let db = Db::open(Some(&path)).unwrap();
        let mode: String = db.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        assert_eq!((db.get("kept").unwrap(), db.get("new").unwrap()), (Some(vec![42]), Some(b"x".to_vec())));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// TL N1 on #715: a durable write inside a `NORMAL` batch is a bug in
    /// debug builds; only my own fetched records may fold into one.
    #[test]
    #[cfg(debug_assertions)]
    fn a_durable_write_in_a_normal_batch_is_caught() {
        let dir = std::env::temp_dir().join(format!("mvs-db-n1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(Some(&dir.join("core.db"))).unwrap();
        db.begin(false).unwrap();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.save_profile(&[1; 32], b"{}")));
        assert!(caught.is_err(), "a secret-class write slipped into a NORMAL batch");
        db.end(false).unwrap();
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Durable writes go back to `NORMAL` after their commit; a batch
    /// commits as one or leaves nothing; batches don't nest.
    #[test]
    fn durable_writes_and_batches() {
        let dir = std::env::temp_dir().join(format!("mvs-db-durable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(Some(&dir.join("core.db"))).unwrap();
        let sync = |db: &Db| -> i64 { db.conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap() };
        db.save_profile(&[1; 32], b"{}").unwrap();
        db.add_server(ServerId::from_bytes([2; 32]), 7).unwrap();
        assert_eq!(sync(&db), 1, "back to NORMAL after a durable write");

        db.begin(true).unwrap();
        assert_eq!(sync(&db), 2, "a durable batch runs FULL");
        assert!(db.begin(false).is_err(), "batches don't nest");
        db.set("a", b"1").unwrap();
        db.put_records(&[]).unwrap(); // its own transaction folds into the batch
        db.save_server_secret(&[1; 32], ServerId::from_bytes([2; 32]), &[3; 32]).unwrap();
        db.end(true).unwrap();
        assert_eq!(sync(&db), 1);
        assert_eq!(db.get("a").unwrap(), Some(b"1".to_vec()));

        db.begin(false).unwrap();
        db.set("b", b"2").unwrap();
        db.end(false).unwrap();
        assert_eq!(db.get("b").unwrap(), None, "a failed batch leaves nothing");
        assert!(db.end(true).is_err(), "no batch open");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T17 (Tech Lead on #609): every replaced secret within its keep
    /// stays; past ones go at the next save; the list opens with its server
    /// only, and any tampering fails it.
    #[test]
    fn previous_secrets_are_kept_until_their_time_and_sealed_to_the_server() {
        let db = Db::open(None).unwrap();
        let (key, server, other) = ([1; 32], ServerId::from_bytes([2; 32]), ServerId::from_bytes([3; 32]));
        assert!(db.load_previous_server_secrets(&key, server).unwrap().is_empty());
        let (r1, r2, r3) = (RecordId::from_bytes([1; 32]), RecordId::from_bytes([2; 32]), RecordId::from_bytes([3; 32]));
        db.save_previous_server_secret(&key, server, &[9; 32], r1, 1_000, 0).unwrap();
        db.save_previous_server_secret(&key, server, &[8; 32], r2, 2_000, 500).unwrap();
        let kept: Vec<([u8; 32], RecordId, u64)> = db
            .load_previous_server_secrets(&key, server)
            .unwrap()
            .into_iter()
            .map(|p| (*p.secret, p.replaced_by, p.until_ms))
            .collect();
        assert_eq!(kept, [([9; 32], r1, 1_000), ([8; 32], r2, 2_000)], "both within their keep");
        db.save_previous_server_secret(&key, server, &[7; 32], r3, 3_000, 1_500).unwrap();
        let kept: Vec<u64> = db.load_previous_server_secrets(&key, server).unwrap().into_iter().map(|p| p.until_ms).collect();
        assert_eq!(kept, [2_000, 3_000], "the first one's time passed");
        assert!(db.load_previous_server_secrets(&key, other).unwrap().is_empty());
        let mut blob = db.get(&previous_secret_key(server)).unwrap().unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 1;
        db.set(&previous_secret_key(server), &blob).unwrap();
        assert!(db.load_previous_server_secrets(&key, server).is_err());
    }

    /// A closed server's last purge keeps exactly the records asked for
    /// (its genesis and close); a leave keeps none. The tombstone stays.
    #[test]
    fn a_purge_keeps_only_what_it_is_told_to() {
        let mut db = Db::open(None).unwrap();
        let owner = SigningKey::from_bytes(&[1; 32]);
        let genesis = authority::sign_genesis(&owner, [2; 16], 1, b"{}").unwrap();
        let server = genesis.server();
        let post = |seq, text: &str| {
            authority::sign_control(
                &owner,
                server,
                seq,
                vec![genesis.id()],
                2,
                &Action::Post { text: text.into() },
            )
            .unwrap()
        };
        let (a, b) = (post(1, "a"), post(2, "b"));
        db.put_records(&[genesis.clone(), a.clone(), b.clone()]).unwrap();
        db.add_server(server, 1).unwrap();
        db.mark_closed(server, 5).unwrap();
        assert_eq!(db.closed_servers().unwrap(), [(server, 5)]);

        db.purge_server(server, &[genesis.id(), b.id()], false).unwrap();
        let left: Vec<RecordId> = db.records(server).unwrap().iter().map(Record::id).collect();
        assert_eq!(left.len(), 2);
        assert!(left.contains(&genesis.id()) && left.contains(&b.id()) && !left.contains(&a.id()));
        assert!(!db.has_server(server).unwrap());
        assert_eq!(db.closed_at(server).unwrap(), Some(5), "the tombstone went");
        assert!(db.closed_servers().unwrap().is_empty());

        db.purge_server(server, &[], false).unwrap();
        assert!(db.records(server).unwrap().is_empty());
    }

    /// SL on #715: after a prune (B6-p) or a purge (rule 5) and the scrub
    /// that follows the command or round, the deleted text is in neither
    /// core.db nor core.db-wal.
    #[test]
    fn pruned_and_purged_text_leaves_the_file_and_its_wal() {
        let has = |path: &Path, marker: &[u8]| {
            std::fs::read(path).map(|b| b.windows(marker.len()).any(|w| w == marker)).unwrap_or(false)
        };
        for purge in [false, true] {
            let dir = std::env::temp_dir().join(format!("mvs-db-scrub-{purge}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (path, wal) = (dir.join("core.db"), dir.join("core.db-wal"));
            let mut db = Db::open(Some(&path)).unwrap();
            let owner = SigningKey::from_bytes(&[1; 32]);
            let genesis = authority::sign_genesis(&owner, [2; 16], 1, b"{}").unwrap();
            let server = genesis.server();
            let marker = format!("deleted-text-must-go-{purge}-0123456789");
            // A channel message: the kind a delete or edit prunes (B6-p).
            let post = records::Draft {
                server,
                scope: records::Scope::Channel(records::ChannelId::from_bytes([4; 32])),
                seq: 1,
                deps: vec![genesis.id()],
                auth_deps: vec![],
                ts: 2,
                kind: records::Kind::Message,
                body: marker.clone().into_bytes(),
            }
            .sign(&owner)
            .unwrap();
            db.put_records(&[genesis.clone(), post.clone()]).unwrap();
            db.add_server(server, 1).unwrap();
            let marker = marker.as_bytes();
            assert!(has(&path, marker) || has(&wal, marker), "the test wrote no marker");

            if purge {
                db.purge_server(server, &[], false).unwrap();
            } else {
                db.prune_record(&post.prune().expect("a post prunes")).unwrap();
            }
            db.scrub().unwrap();
            assert!(!has(&path, marker), "core.db holds deleted text (purge {purge})");
            assert!(!has(&wal, marker), "core.db-wal holds deleted text (purge {purge})");
            assert_eq!(std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0), 0);
            drop(db);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// T8-02: a purge takes the server's invite publications and short-link
    /// keys with it, and nothing of another server's.
    #[test]
    fn a_purge_takes_its_invite_rows_and_keys() {
        let mut db = Db::open(None).unwrap();
        let storage = [7u8; 32];
        let (server, other) = (ServerId::from_bytes([1; 32]), ServerId::from_bytes([2; 32]));
        let (invite, theirs) = (RecordId::from_bytes([3; 32]), RecordId::from_bytes([4; 32]));
        db.add_server(server, 1).unwrap();
        db.add_server(other, 1).unwrap();
        for (s, i) in [(server, invite), (other, theirs)] {
            db.save_invite_key(&storage, s, i, &[9; 16]).unwrap();
            assert!(db.put_invite_publication(s, i, b"publication").unwrap());
        }
        // First wins.
        assert!(!db.put_invite_publication(server, invite, b"another").unwrap());
        assert_eq!(*db.load_invite_key(&storage, server, invite).unwrap().unwrap(), [9; 16]);

        db.purge_server(server, &[], false).unwrap();
        assert!(db.invite_publications(server).unwrap().is_empty());
        assert!(db.load_invite_key(&storage, server, invite).unwrap().is_none());
        assert_eq!(db.invite_publications(other).unwrap().len(), 1, "another server's went too");
        assert!(db.load_invite_key(&storage, other, theirs).unwrap().is_some());
    }
}
