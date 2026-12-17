//! In-memory `Store` for kernel tests that do not need a real file store.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use ata_types::api::*;
use ata_types::json::digest;
use ata_types::state::*;

const KEY: [u8; 32] = [14; 32];

/// Everything the in-memory store holds; tests inspect and edit it through `MemoryStore.0`.
#[derive(Default)]
pub struct Data {
    /// Recorded session, once initialized.
    pub session: Option<Session>,
    /// Content-addressed objects by digest.
    pub objects: BTreeMap<String, String>,
    /// Private artifacts by key.
    pub private: BTreeMap<String, String>,
    /// Counter behind the deterministic `random_bytes`.
    pub rng_counter: u64,
    /// Signed event log.
    pub log: Vec<LogEvent>,
    /// Pinned head the log must still reach.
    pub pin: Option<Head>,
    /// Verify history without the signing key (unauthenticated history).
    pub key_unavailable: bool,
    /// Whether a transaction is open.
    pub locked: bool,
}

/// Shared-state store; clones see the same data.
#[derive(Clone, Default)]
pub struct MemoryStore(pub Rc<RefCell<Data>>);

/// Lock guard returned by `MemoryStore::lock`; releases the lock on drop.
pub struct Transaction(MemoryStore);

impl Store for MemoryStore {
    fn peek_session(&self) -> Result<Option<Session>, ApiError> {
        Ok(self.0.borrow().session.clone())
    }

    fn lock(&self) -> Result<Box<dyn StoreTransaction>, ApiError> {
        let mut data = self.0.borrow_mut();
        if data.locked {
            return Err(ApiError {
                code: ErrorCode::Locked,
                message: "held".into(),
            });
        }
        data.locked = true;
        Ok(Box::new(Transaction(self.clone())))
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.0.0.borrow_mut().locked = false;
    }
}

impl StoreTransaction for Transaction {
    fn session(&self) -> Result<Option<Session>, ApiError> {
        Ok(self.0.0.borrow().session.clone())
    }

    fn initialize(&mut self, config: SessionConfig) -> Result<Session, ApiError> {
        let session = Session {
            schema: SESSION_SCHEMA.into(),
            project_id: "1".repeat(32),
            tool: config.tool,
            manifest: config.manifest,
            source: config.source,
            target: config.target,
            workspace: config.workspace,
            snapshot: Some(config.snapshot),
        };
        self.0.0.borrow_mut().session = Some(session.clone());
        Ok(session)
    }

    fn object(&self, hash: String) -> Result<Option<String>, ApiError> {
        // Match the production store's content-addressed read semantics.
        if self
            .0
            .0
            .borrow()
            .objects
            .get(&hash)
            .is_some_and(|text| digest(text) != hash)
        {
            return Err(ApiError {
                code: ErrorCode::InvalidStateFile,
                message: "immutable object digest does not match its name".into(),
            });
        }
        Ok(self.0.0.borrow().objects.get(&hash).cloned())
    }

    fn object_bytes(&self, hash: String) -> Result<Option<Vec<u8>>, ApiError> {
        Ok(self.object(hash)?.map(String::into_bytes))
    }

    fn history(&mut self) -> Result<History, ApiError> {
        let data = self.0.0.borrow();
        let key = SigningKey::new(KEY);
        History::verify(
            data.log.clone(),
            (!data.key_unavailable).then_some(&key),
            data.pin.clone(),
        )
    }

    fn recover(&mut self, at: String) -> Result<(), ApiError> {
        let history = self.history()?;
        let mut data = self.0.0.borrow_mut();
        let event = Event::Recover(RecoveryEvent {
            at,
            reason: history.recovery.unwrap(),
            replaces: data.pin.clone(),
        });
        let line = LogEvent::new(event, history.head(), &SigningKey::new(KEY))?;
        data.pin = Some(line.head());
        data.log.push(line);
        Ok(())
    }

    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError> {
        let mut data = self.0.0.borrow_mut();
        for object in objects {
            assert_eq!(object.digest, digest(&object.bytes));
            let text = String::from_utf8(object.bytes).expect("test objects are UTF-8");
            data.objects.entry(object.digest).or_insert(text);
        }
        let log = LogEvent::new(
            event,
            data.log.last().map(LogEvent::head),
            &SigningKey::new(KEY),
        )?;
        let persisted: LogEvent = log.to_canonical().parse()?;
        data.pin = Some(persisted.head());
        data.log.push(persisted);
        Ok(log)
    }

    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, ApiError> {
        let mut data = self.0.0.borrow_mut();
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let counter = data.rng_counter;
            data.rng_counter += 1;
            let hash = digest(format!("memory-store-rng:{counter}"));
            let hex = &hash[7..];
            for chunk in hex.as_bytes().as_chunks::<2>().0 {
                if out.len() == len {
                    break;
                }
                let byte = u8::from_str_radix(std::str::from_utf8(chunk).unwrap(), 16).unwrap();
                out.push(byte);
            }
        }
        Ok(out)
    }

    fn put_private(&mut self, key: String, content: String) -> Result<(), ApiError> {
        if !ata_types::scenario::is_name(&key) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!("invalid private artifact key {key:?}"),
            });
        }
        self.0.0.borrow_mut().private.insert(key, content);
        Ok(())
    }

    fn get_private(&self, key: String) -> Result<Option<String>, ApiError> {
        if !ata_types::scenario::is_name(&key) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!("invalid private artifact key {key:?}"),
            });
        }
        Ok(self.0.0.borrow().private.get(&key).cloned())
    }
}
