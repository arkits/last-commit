mod app;
mod format;
mod github;

fn main() {
    // `last-commit --print` shows the same data in the terminal, without the UI.
    if std::env::args().any(|a| a == "--print") {
        match github::fetch() {
            Ok(snapshot) => print(&snapshot),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    app::run();
}

fn print(s: &github::Snapshot) {
    let now = chrono::Utc::now();
    println!(
        "{}: {} today, {} in 7 days, {} this year, {}-day streak",
        s.login,
        s.activity.today(),
        s.activity.last_7_days(),
        s.activity.year_total,
        s.activity.streak()
    );
    for c in &s.commits {
        let changes = c.details.as_ref().map_or(String::new(), |d| {
            format!("+{} -{} {}", d.additions, d.deletions, d.checks.as_deref().unwrap_or(""))
        });
        println!(
            "{:>4}  {}  {}@{}  {}  {changes}",
            format::short_age(c.date, now),
            c.short_sha(),
            c.repo,
            c.branch.as_deref().unwrap_or("?"),
            c.headline(),
        );
    }
}
