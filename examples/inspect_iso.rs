mod support;

use std::io::{self, Write};

use iso9660_joliet::Iso9660;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let image = support::image(true);
    let mut iso = Iso9660::open(image.as_slice())?;
    println!("{:?}", iso.namespace());
    iso.walk(|path, entry| {
        println!("{:>5}  {:?}  {path}", entry.size(), entry.kind());
        Ok(())
    })?;

    let file = iso.lookup("Café/要約.txt")?;
    println!("Streaming {}", file.name());
    let mut out = io::stdout().lock();
    let mut offset = 0;
    let mut buffer = [0; 8];
    loop {
        let count = iso.read_range_into(&file, offset, &mut buffer)?;
        if count == 0 {
            break;
        }
        out.write_all(&buffer[..count])?;
        offset += count as u64;
    }
    Ok(())
}
