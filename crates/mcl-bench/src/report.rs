use super::Results;
use serde_json::{Value, json};
use std::process::Command;

fn output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn distribution(samples: &[f64]) -> (f64, f64) {
    let mut ordered = samples.to_vec();
    ordered.sort_by(f64::total_cmp);
    let count = ordered.len();
    let median = (ordered[(count - 1) / 2] + ordered[count / 2]) / 2.0;
    let p95 = ordered[(count * 95).div_ceil(100) - 1];
    (median, p95)
}

pub(super) fn report(runs: &[Results], warmups: usize, delay_ms: u64) -> Value {
    let mut rows = Vec::new();
    for (index, row) in runs[0].rows.iter().enumerate() {
        let samples: Vec<_> = runs
            .iter()
            .map(|run| {
                let current = &run.rows[index];
                assert_eq!((row.name, row.unit), (current.name, current.unit));
                current.value
            })
            .collect();
        let rates: Vec<_> = runs
            .iter()
            .filter_map(|run| run.rows[index].throughput)
            .collect();
        let (median, p95) = distribution(&samples);
        let throughput = (!rates.is_empty()).then(|| distribution(&rates).0);
        rows.push(json!({
            "name": row.name, "unit": row.unit, "value": median, "median": median,
            "p95": p95, "samples": samples, "throughput_bps": throughput,
            "throughput_samples_bps": rates, "note": row.note,
        }));
    }
    json!({
        "generated": mcl_core::util::time::rfc3339_now(),
        "commit": output("git", &["rev-parse", "HEAD"]),
        "dirty": output("git", &["status", "--porcelain"]).map(|s| !s.is_empty()),
        "rustc": output("rustc", &["--version"]),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "debug_assertions": cfg!(debug_assertions),
        "configuration": {
            "samples": runs.len(), "warmups": warmups, "delay_ms": delay_ms,
            "concurrency": 64, "hash_workers": 8, "percentile": "nearest-rank",
        },
        "traffic": runs.iter().map(|run| &run.traffic).collect::<Vec<_>>(),
        "rows": rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_and_nearest_rank_include_slow_samples() {
        assert_eq!(distribution(&[3.0]), (3.0, 3.0));
        assert_eq!(distribution(&[8.0, 1.0, 2.0, 4.0]), (3.0, 8.0));
        let samples: Vec<_> = (1..=21).map(f64::from).collect();
        assert_eq!(distribution(&samples), (11.0, 20.0));
    }
}
