use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use netwatch_db::rollups::{rollup, Granularity};
use sqlx::PgPool;
use tokio::{sync::watch, time::Instant};
use tracing::error;

pub async fn run(pool: PgPool, mut shutdown: watch::Receiver<bool>) -> Result<()> {
    let mut ticker = tokio::time::interval(Duration::from_secs(30));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut next_hour = Instant::now();
    let mut next_day = Instant::now();
    loop {
        tokio::select! {
            _ = shutdown.changed() => return Ok(()),
            _ = ticker.tick() => {
                if let Err(error) = rollup(&pool, Granularity::Minute, Utc::now()).await {
                    error!(granularity = ?Granularity::Minute, %error, "rollup failed; watermark was not advanced");
                    continue;
                }
                if Instant::now() >= next_hour {
                    match rollup(&pool, Granularity::Hour, Utc::now()).await {
                        Ok(_) => next_hour = Instant::now() + Duration::from_secs(5 * 60),
                        Err(error) => {
                            error!(granularity = ?Granularity::Hour, %error, "rollup failed; watermark was not advanced");
                            continue;
                        }
                    }
                }
                if Instant::now() >= next_day {
                    match rollup(&pool, Granularity::Day, Utc::now()).await {
                        Ok(_) => next_day = Instant::now() + Duration::from_secs(60 * 60),
                        Err(error) => error!(granularity = ?Granularity::Day, %error, "rollup failed; watermark was not advanced"),
                    }
                }
            }
        }
    }
}
