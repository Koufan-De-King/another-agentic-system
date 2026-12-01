//! An in-memory store of the definitions of people's MCP servers: the reference implementation of
//! the conformance suite (`user_tool_server_store_conformance!`), and what a test of the
//! application puts in the bundle when it needs servers to be kept.

use orch_cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;

use orch_core::UserId;

use crate::{
    MAX_USER_TOOL_SERVERS, ServerRevision, StoredServer, UserToolServer, UserToolServerId,
    UserToolServerState, UserToolServerStore, UserToolServerStoreError,
};

#[derive(Debug, Default)]
struct State {
    /// Ordered by `(owner, id)`, so a listing is ordered by id.
    servers: BTreeMap<(UserId, UserToolServerId), StoredServer>,
    /// The last revision handed out, for every key: one counter for the whole store, so that a
    /// revision is never reused, not even by a definition that was deleted and added again.
    last: u64,
    down: bool,
}

impl State {
    fn next_revision(&mut self) -> ServerRevision {
        self.last += 1;
        ServerRevision::new(self.last)
    }
}

/// The in-memory [`UserToolServerStore`]. Cheap to clone: clones share the definitions, so a test
/// keeps one to look into while the application holds another.
#[derive(Debug, Clone, Default)]
pub struct MemoryUserToolServers {
    state: Arc<Cell<State>>,
}

impl MemoryUserToolServers {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Like `lock`, for a call: refused while the store is [down](Self::set_down).
    fn up(&self) -> Result<&Cell<State>, UserToolServerStoreError> {
        if self.state.with(|state| state.down) {
            return Err(UserToolServerStoreError::unavailable(
                "the in-memory store was taken down",
            ));
        }
        Ok(self.state.as_ref())
    }

    /// Makes every call fail as a store that cannot be reached would
    /// ([`UserToolServerStoreError::Unavailable`]) until it is set up again; nothing is lost.
    pub fn set_down(&self, down: bool) {
        self.state.with(|state| state.down = down);
    }

    /// How many definitions are kept, of every owner.
    pub fn len(&self) -> usize {
        self.state.with(|state| state.servers.len())
    }

    /// Whether no definition is kept.
    pub fn is_empty(&self) -> bool {
        self.state.with(|state| state.servers.is_empty())
    }
}

impl UserToolServerStore for MemoryUserToolServers {
    async fn insert(
        &self,
        owner: &UserId,
        server: &UserToolServer,
    ) -> Result<ServerRevision, UserToolServerStoreError> {
        self.up()?.with(|state| {
            let key = (owner.clone(), server.id().clone());
            if state.servers.contains_key(&key) {
                return Err(UserToolServerStoreError::Exists);
            }
            let held = state.servers.keys().filter(|(o, _)| o == owner).count();
            if held >= MAX_USER_TOOL_SERVERS {
                return Err(UserToolServerStoreError::TooMany {
                    limit: MAX_USER_TOOL_SERVERS,
                });
            }
            let revision = state.next_revision();
            state
                .servers
                .insert(key, StoredServer::new(server.clone(), revision));
            Ok(revision)
        })
    }

    async fn get(
        &self,
        owner: &UserId,
        id: &UserToolServerId,
    ) -> Result<Option<StoredServer>, UserToolServerStoreError> {
        Ok(self
            .up()?
            .with(|state| state.servers.get(&(owner.clone(), id.clone())).cloned()))
    }

    async fn list(&self, owner: &UserId) -> Result<Vec<StoredServer>, UserToolServerStoreError> {
        Ok(self.up()?.with(|state| {
            state
                .servers
                .iter()
                .filter(|((o, _), _)| o == owner)
                .map(|(_, stored)| stored.clone())
                .collect()
        }))
    }

    async fn replace(
        &self,
        owner: &UserId,
        server: &UserToolServer,
        expected: ServerRevision,
    ) -> Result<ServerRevision, UserToolServerStoreError> {
        self.up()?.with(|state| {
            let key = (owner.clone(), server.id().clone());
            match state.servers.get(&key) {
                None => return Err(UserToolServerStoreError::NotFound),
                Some(kept) if kept.revision() != expected => {
                    return Err(UserToolServerStoreError::Conflict);
                }
                Some(_) => {}
            }
            let revision = state.next_revision();
            state
                .servers
                .insert(key, StoredServer::new(server.clone(), revision));
            Ok(revision)
        })
    }

    async fn set_state(
        &self,
        owner: &UserId,
        id: &UserToolServerId,
        new_state: UserToolServerState,
        expected: ServerRevision,
    ) -> Result<ServerRevision, UserToolServerStoreError> {
        self.up()?.with(|state| {
            let key = (owner.clone(), id.clone());
            let kept = state
                .servers
                .get(&key)
                .ok_or(UserToolServerStoreError::NotFound)?;
            if kept.revision() != expected {
                return Err(UserToolServerStoreError::Conflict);
            }
            let changed = kept.server().clone().with_state(new_state);
            let revision = state.next_revision();
            state
                .servers
                .insert(key, StoredServer::new(changed, revision));
            Ok(revision)
        })
    }

    async fn delete(
        &self,
        owner: &UserId,
        id: &UserToolServerId,
    ) -> Result<(), UserToolServerStoreError> {
        self.up()?
            .with(|state| state.servers.remove(&(owner.clone(), id.clone())));
        Ok(())
    }
}
