//! Aggregate order lines by SKU. Input: SKU, signed quantity and nonnegative
//! unit price in cents (tab-separated). Negative quantities are returns.
#[path = "../../src/checkpoint/point.rs"]
mod point;

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
};

#[derive(Default)]
struct Invoice {
    lines: u64,
    totals: BTreeMap<String, (i64, i64)>,
}

impl Invoice {
    fn add(&mut self, path: &str) -> io::Result<()> {
        for line in BufReader::new(File::open(path)?).lines() {
            let line = line?;
            let mut fields = line.split('\t');
            let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid order line");
            let sku = fields
                .next()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            let mut number = || {
                fields
                    .next()
                    .and_then(|s| s.parse::<i64>().ok())
                    .ok_or_else(invalid)
            };
            let units = number()?;
            let price = number()?;
            if price < 0 || fields.next().is_some() {
                return Err(invalid());
            }
            let (qty, amount) = self.totals.entry(sku.into()).or_default();
            *qty = qty.checked_add(units).ok_or_else(invalid)?;
            let delta = units.checked_mul(price).ok_or_else(invalid)?;
            *amount = amount.checked_add(delta).ok_or_else(invalid)?;
            self.lines += 1;
        }
        Ok(())
    }

    // The durable protocol stores aggregated balances, not original order lines.
    fn save(&self) -> io::Result<()> {
        let mut nonce = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let nonce = u128::from_be_bytes(nonce);
        writeln!(
            File::create_new("progress")?,
            "{}\t{nonce:032x}",
            self.lines
        )?;
        let mut state = File::create_new("state")?;
        writeln!(state, "invoice.v1\t{nonce:032x}")?;
        self.write(state)
    }

    fn restore(&mut self, next: &str) -> io::Result<()> {
        let invalid = || io::Error::other("invalid invoice checkpoint");
        let progress = std::fs::read_to_string("progress")?;
        let (lines, nonce) = progress.trim_end().split_once('\t').ok_or_else(invalid)?;
        self.lines = lines.parse().map_err(|_| invalid())?;
        let mut state = BufReader::new(File::open("state")?).lines();
        if state.next().ok_or_else(invalid)?? != format!("invoice.v1\t{nonce}") {
            return Err(invalid());
        }
        for row in state {
            let row = row?;
            let mut fields = row.split('\t');
            let sku = fields
                .next()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            let mut number = || {
                fields
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(invalid)
            };
            let totals = (number()?, number()?);
            if fields.next().is_some() || self.totals.insert(sku.into(), totals).is_some() {
                return Err(invalid());
            }
        }
        self.add(next)?;
        writeln!(File::create_new("continued")?, "{}\t{nonce}", self.lines)?;
        self.write(File::create_new("invoice.tsv")?)
    }

    fn write(&self, mut out: impl Write) -> io::Result<()> {
        for (sku, (qty, cents)) in &self.totals {
            writeln!(out, "{sku}\t{qty}\t{cents}")?;
        }
        Ok(())
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut invoice = Invoice::default();
    match args.as_slice() {
        [flag, history] if flag == "--tera-save" => {
            invoice.add(history)?;
            invoice.save()
        }
        [flag, next] if flag == "--tera-restore" => invoice.restore(next),
        [flag, history] if flag == "--split" && std::path::Path::new(history).is_absolute() => {
            invoice.add(history)?;
            // Only the count is on disk. The map of balances lives solely in
            // the heap; the history file is outside the continuation's root.
            writeln!(File::create_new("progress")?, "{}", invoice.lines)?;
            // SAFETY: single-threaded, files closed, stdin reserved by terra,
            // no workers, shared mappings or buffered output.
            let name = unsafe { point::checkpoint()? };
            invoice.add(&format!("orders/{name}.tsv"))?;
            invoice.write(File::create_new("invoice.tsv")?)
        }
        [_, ..] if args[0] != "--split" => {
            for file in args {
                invoice.add(&file)?;
            }
            invoice.write(io::stdout().lock())
        }
        _ => Err(io::Error::other(
            "invoice FILE... | --split /absolute/history.tsv",
        )),
    }
}
