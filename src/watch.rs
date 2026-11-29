use crate::{Job, build_and_run, error, info, sources::is_java};
use anyhow::{Context, Result};
use notify_debouncer_mini::{
    DebounceEventResult, DebouncedEventBatch, new_debouncer,
    notify::RecursiveMode,
};
use owo_colors::OwoColorize;
use std::path::PathBuf;
use std::time::Duration;

pub async fn watch(inputs: &[PathBuf], job: &Job) -> Result<i32> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut debouncer = new_debouncer(
        Duration::from_millis(200),
        move |res: DebounceEventResult| {
            let changed = match res {
                Ok(DebouncedEventBatch::Events(events)) => {
                    events.iter().any(|e| is_java(&e.path))
                }
                // Rescan (missed events) and future variants: rebuild to be safe
                Ok(_) => true,
                Err(_) => false,
            };
            if changed {
                let _ = tx.send(());
            }
        },
    )?;

    let mut targets: Vec<(PathBuf, RecursiveMode)> = Vec::new();
    for input in inputs {
        let abs = std::path::absolute(input)?;
        // Watch a file's parent dir: editors save by replacing the file
        let target = if abs.is_dir() {
            (abs, RecursiveMode::Recursive)
        } else {
            let parent = abs.parent().map(PathBuf::from).unwrap_or_default();
            (parent, RecursiveMode::NonRecursive)
        };
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    for (path, mode) in &targets {
        debouncer
            .watcher()
            .watch(path, *mode)
            .with_context(|| format!("watching {}", path.display()))?;
    }

    loop {
        // A change mid-build or mid-run drops the future, killing the child
        let finished = tokio::select! {
            res = build_and_run(inputs, job) => Some(res),
            _ = rx.recv() => None,
            _ = tokio::signal::ctrl_c() => return Ok(130),
        };
        if let Some(res) = finished {
            if let Err(e) = res {
                eprintln!("{}", error!("{:#}", e));
            }
            println!("{}", info!("Watch", "waiting for changes…"));
            tokio::select! {
                changed = rx.recv() => if changed.is_none() { return Ok(0) },
                _ = tokio::signal::ctrl_c() => return Ok(130),
            }
        }
        while rx.try_recv().is_ok() {}
        println!("\n{}", info!("Watch", "change detected, rebuilding"));
    }
}
