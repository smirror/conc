//! Build a sorted word frequency table, processing input files in parallel.
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    process::ExitCode,
    thread,
};

fn count(path: String) -> io::Result<BTreeMap<String, usize>> {
    let mut counts = BTreeMap::new();
    for word in fs::read_to_string(path)?.split_whitespace() {
        *counts.entry(word.to_lowercase()).or_default() += 1;
    }
    Ok(counts)
}

fn run() -> io::Result<()> {
    let mut args = env::args().skip(1);
    if args.len() < 2 {
        return Err(io::Error::other("usage: wordcount OUTPUT INPUT..."));
    }
    let output = args.next().unwrap();
    let mut workers = Vec::new();
    for path in args {
        workers.push(thread::Builder::new().spawn(move || count(path))?);
    }
    let mut totals = BTreeMap::<String, usize>::new();
    for worker in workers {
        let counts = worker
            .join()
            .map_err(|_| io::Error::other("worker panicked"))??;
        for (word, n) in counts {
            *totals.entry(word).or_default() += n;
        }
    }
    let mut table = io::BufWriter::new(fs::File::create(output)?);
    for (word, n) in &totals {
        writeln!(table, "{word}\t{n}")?;
    }
    table.flush()?;
    println!("{} distinct words", totals.len());
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wordcount: {error}");
            ExitCode::FAILURE
        }
    }
}
