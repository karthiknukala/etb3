use crate::Result;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::path::Path;

pub type Digest = [u8; 32];
pub type Principal = [u8; 32];

pub fn encode<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    ciborium::into_writer(value, &mut bytes)?;
    Ok(bytes)
}
pub fn digest(bytes: &[u8]) -> Digest {
    Sha256::digest(bytes).into()
}
pub fn id<T: Serialize + ?Sized>(value: &T) -> Result<Digest> {
    Ok(digest(&encode(value)?))
}
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|x| format!("{x:02x}")).collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Signed<T> {
    pub author: Principal,
    pub value: T,
    pub signature: Vec<u8>,
}

impl<T: Serialize> Signed<T> {
    fn message(value: &T, domain: &str) -> Result<Vec<u8>> {
        encode(&("evidential-toolbus/v1", domain, value))
    }
    pub fn new(value: T, key: &SigningKey, domain: &str) -> Result<Self> {
        let signature = key.sign(&Self::message(&value, domain)?);
        Ok(Self {
            author: key.verifying_key().to_bytes(),
            value,
            signature: signature.to_bytes().to_vec(),
        })
    }
    pub fn verify(&self, domain: &str) -> Result<()> {
        let key = VerifyingKey::from_bytes(&self.author)?;
        key.verify_strict(
            &Self::message(&self.value, domain)?,
            &Signature::from_slice(&self.signature)?,
        )?;
        Ok(())
    }
}

pub struct Store(Connection);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Operation {
    Started,
    Uncertain,
    Complete(Vec<u8>),
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS artifact (id BLOB PRIMARY KEY, content BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS operation (
                id TEXT PRIMARY KEY, request BLOB NOT NULL, receipt BLOB
            );",
        )?;
        Ok(Self(db))
    }
    pub fn put(&self, bytes: &[u8]) -> Result<Digest> {
        let id = digest(bytes);
        self.0.execute(
            "INSERT OR IGNORE INTO artifact VALUES (?1, ?2)",
            params![id, bytes],
        )?;
        Ok(id)
    }
    pub fn get(&self, id: Digest) -> Result<Vec<u8>> {
        let bytes: Vec<u8> =
            self.0
                .query_row("SELECT content FROM artifact WHERE id=?1", [id], |r| {
                    r.get(0)
                })?;
        if digest(&bytes) != id {
            return Err("artifact digest mismatch".into());
        }
        Ok(bytes)
    }
    pub fn begin(&mut self, operation: &str, request: Digest) -> Result<Operation> {
        let tx = self
            .0
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing: Option<(Digest, Option<Vec<u8>>)> = tx
            .query_row(
                "SELECT request, receipt FROM operation WHERE id=?1",
                [operation],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let outcome = match existing {
            Some((previous, _)) if previous != request => {
                return Err("operation identity reused for different request".into());
            }
            Some((_, Some(receipt))) => Operation::Complete(receipt),
            Some((_, None)) => Operation::Uncertain,
            None => {
                tx.execute(
                    "INSERT INTO operation VALUES (?1, ?2, NULL)",
                    params![operation, request],
                )?;
                Operation::Started
            }
        };
        tx.commit()?;
        Ok(outcome)
    }
    pub fn finish(&self, operation: &str, request: Digest, receipt: &[u8]) -> Result<()> {
        if self.0.execute(
            "UPDATE operation SET receipt=?3 WHERE id=?1 AND request=?2 AND (receipt IS NULL OR receipt=?3)",
            params![operation, request, receipt],
        )? != 1 {
            return Err("receipt does not match operation".into());
        }
        Ok(())
    }
}
