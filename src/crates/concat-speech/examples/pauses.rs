// SPDX-License-Identifier: AGPL-3.0-or-later

//! Inspect an audio window with the same local detector available to the editor.

use std::path::Path;

use concat_host::AppDirs;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let source = args.next().ok_or("pass an audio or video file")?;
    let data = args
        .next()
        .ok_or("pass a directory for local detector files")?;
    let duration = args
        .next()
        .ok_or("pass the window duration in seconds")?
        .parse()?;
    let minimum = args.next().as_deref().unwrap_or("0.8").parse()?;
    let dirs = AppDirs::under(Path::new(&data));
    let spans = concat_speech::pauses::detect(&dirs, &source, 0.0, duration, None, minimum)?;
    println!("{}", serde_json::to_string(&spans)?);
    Ok(())
}
