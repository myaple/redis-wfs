//! A tiny round-robin pool of auto-reconnecting multiplexed connections, optionally
//! spread over read replicas.

use std::sync::atomic::{AtomicUsize, Ordering};

use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use wfs_core::StoreError;

/// Round-robin set of [`ConnectionManager`]s per Redis server. Each connection is
/// multiplexed, so a handful is enough to saturate a server while spreading reply
/// parsing. With replicas, each query is pinned to one server (see
/// [`RedisPool::pick_server`]) so that all of its commands see the same data.
pub struct RedisPool {
    servers: Vec<Vec<ConnectionManager>>,
    next_server: AtomicUsize,
    next_conn: AtomicUsize,
}

impl RedisPool {
    pub async fn connect(url: &str, size: usize) -> Result<Self, StoreError> {
        Self::connect_with_timeout(url, size, std::time::Duration::from_secs(30)).await
    }

    /// Connect to one server with an explicit per-command response timeout.
    pub async fn connect_with_timeout(
        url: &str,
        size: usize,
        response_timeout: std::time::Duration,
    ) -> Result<Self, StoreError> {
        Self::connect_many(&[url.to_string()], size, response_timeout).await
    }

    /// Connect `size` connections to each of `urls` (primary first, then replicas).
    pub async fn connect_many(
        urls: &[String],
        size: usize,
        response_timeout: std::time::Duration,
    ) -> Result<Self, StoreError> {
        if urls.is_empty() {
            return Err(StoreError::Backend("no Redis URL configured".into()));
        }
        let cfg = ConnectionManagerConfig::new()
            .set_number_of_retries(3)
            .set_connection_timeout(Some(std::time::Duration::from_secs(5)))
            .set_response_timeout(Some(response_timeout));
        let mut servers = Vec::with_capacity(urls.len());
        for url in urls {
            let client = redis::Client::open(url.as_str())
                .map_err(|e| StoreError::Backend(e.to_string()))?;
            let mut conns = Vec::with_capacity(size.max(1));
            for _ in 0..size.max(1) {
                conns.push(
                    ConnectionManager::new_with_config(client.clone(), cfg.clone())
                        .await
                        .map_err(|e| StoreError::Backend(format!("{url}: {e}")))?,
                );
            }
            servers.push(conns);
        }
        Ok(RedisPool {
            servers,
            next_server: AtomicUsize::new(0),
            next_conn: AtomicUsize::new(0),
        })
    }

    /// Choose a server for one query (round robin).
    pub fn pick_server(&self) -> usize {
        self.next_server.fetch_add(1, Ordering::Relaxed) % self.servers.len()
    }

    /// Next connection to `server`.
    pub fn get_on(&self, server: usize) -> ConnectionManager {
        let conns = &self.servers[server % self.servers.len()];
        conns[self.next_conn.fetch_add(1, Ordering::Relaxed) % conns.len()].clone()
    }

    /// Next connection to the primary.
    pub fn get(&self) -> ConnectionManager {
        self.get_on(0)
    }

    /// Connections per server.
    pub fn size(&self) -> usize {
        self.servers[0].len()
    }

    /// Number of servers (primary plus replicas).
    pub fn servers(&self) -> usize {
        self.servers.len()
    }
}
