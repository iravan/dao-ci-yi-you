use crate::area::{self, COMMENT_TTL_SECS, PRESENCE_TTL_SECS};
use chrono::{DateTime, Utc};
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::OnceCell;
use uuid::Uuid;

const POST_SCRIPT: &str = r#"
local token = redis.call('GET', KEYS[1])
if token ~= ARGV[1] then
  return 0
end
local presence = redis.call('GET', KEYS[2])
if presence ~= ARGV[1] then
  return -1
end
redis.call('SET', KEYS[3], ARGV[2], 'EX', ARGV[5])
redis.call('ZADD', KEYS[4], ARGV[3], ARGV[4])
redis.call('DEL', KEYS[1])
redis.call('ZADD', KEYS[5], ARGV[6], ARGV[1] .. '|' .. ARGV[4])
local count = redis.call('INCR', KEYS[6])
if tonumber(count) >= 2 then
  redis.call('GEOADD', KEYS[7], ARGV[7], ARGV[8], ARGV[1])
end
redis.call('SET', KEYS[8], ARGV[9], 'EX', ARGV[10])
return count
"#;

const HEARTBEAT_SCRIPT: &str = r#"
local area = ARGV[1]
local now = tonumber(ARGV[2])
local ttl = tonumber(ARGV[3])
local release = tonumber(ARGV[4])
local user = ARGV[5]

redis.call('SET', KEYS[1], area, 'EX', ttl)
redis.call('ZADD', KEYS[4], now, user)

local token = redis.call('GET', KEYS[2])
if token == area then
  redis.call('EXPIRE', KEYS[2], ttl)
  redis.call('DEL', KEYS[3])
  return {1, 0, 0}
end

if token then
  redis.call('DEL', KEYS[2])
  redis.call('SET', KEYS[3], area .. '|' .. tostring(now + release), 'EX', ttl)
  return {0, 1, release}
end

local wait_raw = redis.call('GET', KEYS[3])
if wait_raw then
  local sep = string.find(wait_raw, '|', 1, true)
  if sep then
    local wait_area = string.sub(wait_raw, 1, sep - 1)
    local wait_until = tonumber(string.sub(wait_raw, sep + 1)) or 0
    if wait_area == area then
      if wait_until <= now then
        redis.call('SET', KEYS[2], area, 'EX', ttl)
        redis.call('DEL', KEYS[3])
        return {1, 0, 0}
      end
      redis.call('EXPIRE', KEYS[3], ttl)
      return {0, 0, wait_until - now}
    end
  end
end

redis.call('SET', KEYS[3], area .. '|' .. tostring(now + release), 'EX', ttl)
return {0, 0, release}
"#;

const FORGET_SCRIPT: &str = r#"
local removed = redis.call('ZREM', KEYS[1], ARGV[2])
local expired = redis.call('ZREM', KEYS[2], ARGV[3])
if removed == 0 and expired == 0 then
  return tonumber(redis.call('GET', KEYS[3])) or 0
end
local count = redis.call('DECR', KEYS[3])
if tonumber(count) < 2 then
  redis.call('ZREM', KEYS[4], ARGV[1])
end
if tonumber(count) <= 0 then
  redis.call('DEL', KEYS[3], KEYS[1])
  return 0
end
return count
"#;

#[derive(Clone)]
pub struct Store {
    redis: ConnectionManager,
    step: f64,
    release_secs: u64,
}

#[derive(Clone)]
pub struct LazyStore {
    redis_url: String,
    step: f64,
    release_secs: u64,
    inner: Arc<OnceCell<Store>>,
}

impl LazyStore {
    pub fn lazy(redis_url: String, step: f64, release_secs: u64) -> Self {
        Self {
            redis_url,
            step,
            release_secs,
            inner: Arc::new(OnceCell::new()),
        }
    }

    pub fn from_store(store: Store) -> Self {
        let step = store.step;
        let release_secs = store.release_secs;
        let cell = OnceCell::new();
        let _ = cell.set(store);
        Self {
            redis_url: String::new(),
            step,
            release_secs,
            inner: Arc::new(cell),
        }
    }

    pub fn step(&self) -> f64 {
        self.step
    }

    pub async fn get(&self) -> Result<&Store, ()> {
        self.inner
            .get_or_try_init(|| async {
                let redis = connect(&self.redis_url).await.map_err(|err| {
                    eprintln!("redis connect failed: {err}");
                })?;
                Ok(Store::new(redis, self.step, self.release_secs))
            })
            .await
    }
}

#[derive(Debug)]
pub enum PostError {
    NoToken,
    WrongArea,
    Redis,
}

#[derive(Serialize, Deserialize, Clone)]
struct StoredComment {
    text: String,
    area: String,
    created_at: String,
}

#[derive(Serialize, Clone)]
pub struct Comment {
    pub id: String,
    pub text: String,
    pub area: String,
    pub created_at: String,
}

#[derive(Serialize, Clone)]
pub struct BusyArea {
    pub area: String,
    pub count: i64,
    pub south: f64,
    pub west: f64,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct HeartbeatReply {
    pub area: String,
    pub token: Option<String>,
    pub cleared: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
}

#[derive(Serialize, Clone)]
pub struct ExpiredNote {
    pub id: String,
    pub area: String,
    pub count: i64,
}

impl Store {
    pub fn new(redis: ConnectionManager, step: f64, release_secs: u64) -> Self {
        Self {
            redis,
            step,
            release_secs,
        }
    }

    pub fn step(&self) -> f64 {
        self.step
    }

    pub async fn post(
        &self,
        user: &str,
        area: &str,
        text: &str,
    ) -> Result<(Comment, i64), PostError> {
        let id = Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let stored = StoredComment {
            text: text.to_string(),
            area: area.to_string(),
            created_at: created_at.clone(),
        };
        let body = serde_json::to_string(&stored).map_err(|_| PostError::Redis)?;
        let score = Utc::now().timestamp();
        let (lon, lat) = cell_center(area, self.step).ok_or(PostError::Redis)?;
        let wait_value = format!("{area}|{}", score + self.release_secs as i64);
        let mut redis = self.redis.clone();
        let code: i64 = redis::cmd("EVAL")
            .arg(POST_SCRIPT)
            .arg(8)
            .arg(format!("token:{user}"))
            .arg(format!("presence:{user}"))
            .arg(format!("comment:{id}"))
            .arg(format!("area:{area}"))
            .arg("expire")
            .arg(format!("count:{area}"))
            .arg("busy")
            .arg(format!("wait:{user}"))
            .arg(area)
            .arg(body)
            .arg(score)
            .arg(&id)
            .arg(COMMENT_TTL_SECS)
            .arg(score + COMMENT_TTL_SECS)
            .arg(lon)
            .arg(lat)
            .arg(wait_value)
            .arg(PRESENCE_TTL_SECS)
            .query_async(&mut redis)
            .await
            .map_err(|_| PostError::Redis)?;
        match code {
            count if count > 0 => Ok((
                Comment {
                    id,
                    text: text.to_string(),
                    area: area.to_string(),
                    created_at,
                },
                count,
            )),
            -1 => Err(PostError::WrongArea),
            _ => Err(PostError::NoToken),
        }
    }

    pub async fn comments(&self, area: &str) -> Result<Vec<Comment>, ()> {
        let mut redis = self.redis.clone();
        let ids: Vec<String> = redis::cmd("ZRANGE")
            .arg(format!("area:{area}"))
            .arg(0)
            .arg(-1)
            .query_async(&mut redis)
            .await
            .map_err(|_| ())?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut mget = redis::cmd("MGET");
        for id in &ids {
            mget.arg(format!("comment:{id}"));
        }
        let raws: Vec<Option<String>> = mget.query_async(&mut redis).await.map_err(|_| ())?;
        let mut comments = Vec::with_capacity(ids.len());
        for (id, raw) in ids.into_iter().zip(raws) {
            match raw {
                Some(body) if !expired(&body) => {
                    if let Ok(stored) = serde_json::from_str::<StoredComment>(&body) {
                        comments.push(Comment {
                            id,
                            text: stored.text,
                            area: stored.area,
                            created_at: stored.created_at,
                        });
                    }
                }
                raw => {
                    self.forget(area, &id).await?;
                    if raw.is_some() {
                        let _: i32 = redis::cmd("DEL")
                            .arg(format!("comment:{id}"))
                            .query_async(&mut redis)
                            .await
                            .map_err(|_| ())?;
                    }
                }
            }
        }
        Ok(comments)
    }

    pub async fn busy(
        &self,
        south: f64,
        west: f64,
        north: f64,
        east: f64,
    ) -> Result<Vec<BusyArea>, ()> {
        let areas = if west <= east {
            self.geosearch(south, west, north, east).await?
        } else {
            let mut areas = self.geosearch(south, west, north, 180.0).await?;
            areas.extend(self.geosearch(south, -180.0, north, east).await?);
            areas
        };
        if areas.is_empty() {
            return Ok(Vec::new());
        }
        let mut redis = self.redis.clone();
        let mut counts = redis::cmd("MGET");
        for area in &areas {
            counts.arg(format!("count:{area}"));
        }
        let counts: Vec<Option<i64>> = counts.query_async(&mut redis).await.map_err(|_| ())?;
        let mut busy = Vec::new();
        for (area, count) in areas.into_iter().zip(counts) {
            let Some(count) = count else { continue };
            if count < 2 || !area::intersects(&area, south, west, north, east, self.step) {
                continue;
            }
            let Some((cell_south, cell_west)) = area::southwest(&area, self.step) else {
                continue;
            };
            busy.push(BusyArea {
                area,
                count,
                south: cell_south,
                west: cell_west,
            });
        }
        Ok(busy)
    }

    pub async fn heartbeat(
        &self,
        user: &str,
        latitude: f64,
        longitude: f64,
    ) -> Result<HeartbeatReply, ()> {
        let area = area::area_id(latitude, longitude, self.step);
        let now = Utc::now().timestamp();
        let mut redis = self.redis.clone();
        let result: Vec<i64> = redis::cmd("EVAL")
            .arg(HEARTBEAT_SCRIPT)
            .arg(4)
            .arg(format!("presence:{user}"))
            .arg(format!("token:{user}"))
            .arg(format!("wait:{user}"))
            .arg("active")
            .arg(&area)
            .arg(now)
            .arg(PRESENCE_TTL_SECS)
            .arg(self.release_secs as i64)
            .arg(user)
            .query_async(&mut redis)
            .await
            .map_err(|_| ())?;
        if result.len() < 3 {
            return Err(());
        }
        let has_token = result[0] != 0;
        let cleared = result[1] != 0;
        let retry = result[2];
        Ok(HeartbeatReply {
            token: has_token.then(|| area.clone()),
            area,
            cleared,
            retry_after: (!has_token && retry > 0).then_some(retry as u64),
        })
    }

    pub async fn token(&self, user: &str) -> Option<String> {
        let mut redis = self.redis.clone();
        redis::cmd("GET")
            .arg(format!("token:{user}"))
            .query_async(&mut redis)
            .await
            .ok()
            .flatten()
    }

    /// Runs `sweep` at most once per `min_interval_secs` across all function
    /// instances so idle deployments do zero background work.
    pub async fn maybe_sweep(&self, min_interval_secs: u64) -> Result<(), ()> {
        let mut redis = self.redis.clone();
        let acquired: redis::Value = redis::cmd("SET")
            .arg("sweep:lock")
            .arg("1")
            .arg("EX")
            .arg(min_interval_secs)
            .arg("NX")
            .query_async(&mut redis)
            .await
            .map_err(|_| ())?;
        if matches!(acquired, redis::Value::Okay) {
            let _ = self.sweep().await?;
        }
        Ok(())
    }

    pub async fn sweep(&self) -> Result<Vec<ExpiredNote>, ()> {
        let now = Utc::now().timestamp();
        let mut redis = self.redis.clone();
        let _: i64 = redis::cmd("ZREMRANGEBYSCORE")
            .arg("active")
            .arg("-inf")
            .arg(format!("({}", now - PRESENCE_TTL_SECS))
            .query_async(&mut redis)
            .await
            .map_err(|_| ())?;
        let due: Vec<String> = redis::cmd("ZRANGEBYSCORE")
            .arg("expire")
            .arg("-inf")
            .arg(now)
            .query_async(&mut redis)
            .await
            .map_err(|_| ())?;
        let mut expired = Vec::new();
        for member in due {
            let Some((area, id)) = member.rsplit_once('|') else {
                let _: i32 = redis::cmd("ZREM")
                    .arg("expire")
                    .arg(&member)
                    .query_async(&mut redis)
                    .await
                    .map_err(|_| ())?;
                continue;
            };
            let count = self.forget(area, id).await?;
            expired.push(ExpiredNote {
                id: id.to_string(),
                area: area.to_string(),
                count,
            });
        }
        Ok(expired)
    }

    async fn geosearch(
        &self,
        south: f64,
        west: f64,
        north: f64,
        east: f64,
    ) -> Result<Vec<String>, ()> {
        let south = south - self.step;
        let north = north + self.step;
        let west = west - self.step;
        let east = east + self.step;
        let lat = (south + north) / 2.0;
        let lon = (west + east) / 2.0;
        let height = (north - south).abs() * 111_320.0;
        let width = (east - west).abs() * 111_320.0 * lat.to_radians().cos().abs().max(0.2);
        let mut redis = self.redis.clone();
        redis::cmd("GEOSEARCH")
            .arg("busy")
            .arg("FROMLONLAT")
            .arg(lon)
            .arg(lat)
            .arg("BYBOX")
            .arg(width.max(1.0))
            .arg(height.max(1.0))
            .arg("M")
            .query_async(&mut redis)
            .await
            .map_err(|_| ())
    }

    async fn forget(&self, area: &str, id: &str) -> Result<i64, ()> {
        let mut redis = self.redis.clone();
        redis::cmd("EVAL")
            .arg(FORGET_SCRIPT)
            .arg(4)
            .arg(format!("area:{area}"))
            .arg("expire")
            .arg(format!("count:{area}"))
            .arg("busy")
            .arg(area)
            .arg(id)
            .arg(format!("{area}|{id}"))
            .query_async(&mut redis)
            .await
            .map_err(|_| ())
    }
}

fn cell_center(area: &str, step: f64) -> Option<(f64, f64)> {
    let (lat, lng) = area::southwest(area, step)?;
    Some((lng + step / 2.0, lat + step / 2.0))
}

fn expired(body: &str) -> bool {
    let Ok(stored) = serde_json::from_str::<StoredComment>(body) else {
        return true;
    };
    let Ok(created) = DateTime::parse_from_rfc3339(&stored.created_at) else {
        return true;
    };
    Utc::now().signed_duration_since(created.with_timezone(&Utc))
        >= chrono::Duration::seconds(COMMENT_TTL_SECS)
}

pub async fn connect(url: &str) -> Result<ConnectionManager, redis::RedisError> {
    let client = redis::Client::open(url)?;
    client.get_connection_manager().await
}
