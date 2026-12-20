//! Gallery commands (decision 0067): `pinshuo image add|list|edit|swap|rm|path`.
//!
//! The same library (`pinshuo_config::gallery`) as the settings page, so both write identical files. Like the vocabulary commands these work on files and need no running Gateway.
//! A picture is named by its number (up to four digits) or by its id (16 hex digits, as `list` shows). A title, keyword or file name is written only to the command's own output, never to a log.

use std::path::PathBuf;

use clap::Subcommand;
use pinshuo_config::gallery::{Edit, Gallery, GalleryError, Picture};
use serde_json::{json, Value};

use crate::{Ctx, Failure, Output};

#[derive(Subcommand)]
pub enum ImageCommand {
    /// List the pictures by number, with their keywords and the pinyin the keywords are matched by
    List {
        /// Only pictures that have this keyword (exact word, ignoring ASCII case)
        #[arg(long, value_name = "WORD")]
        keyword: Option<String>,
    },
    /// Add pictures (PNG, JPEG, still WebP or GIF, at most 8 MiB each). Each gets the smallest free number; the title is taken from the file name unless --title is given
    Add {
        #[arg(required = true, num_args = 1..)]
        files: Vec<PathBuf>,
        /// Title (only with a single file)
        #[arg(long)]
        title: Option<String>,
        /// Keyword, `word` or `word=spelling/spelling` for a hand-written pinyin; repeat for several (only with a single file)
        #[arg(long = "keyword", value_name = "WORD")]
        keywords: Vec<String>,
        /// A number to give instead of the smallest free one (only with a single file)
        #[arg(long)]
        number: Option<u32>,
    },
    /// Change a picture's title, number or keywords. --keyword replaces the whole list; --add-keyword and --remove-keyword change it by one word
    Edit {
        /// Number or id
        picture: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        number: Option<u32>,
        #[arg(long = "keyword", value_name = "WORD", conflicts_with_all = ["add_keywords", "remove_keywords"])]
        keywords: Vec<String>,
        /// Remove all keywords
        #[arg(long, conflicts_with_all = ["keywords", "add_keywords", "remove_keywords"])]
        no_keywords: bool,
        #[arg(long = "add-keyword", value_name = "WORD")]
        add_keywords: Vec<String>,
        #[arg(long = "remove-keyword", value_name = "WORD")]
        remove_keywords: Vec<String>,
    },
    /// Exchange the numbers of two pictures
    Swap { a: String, b: String },
    /// Remove pictures and delete their files (cannot be undone)
    Rm {
        #[arg(required = true, num_args = 1..)]
        pictures: Vec<String>,
    },
    /// Show the gallery directory
    Path,
}

fn gallery(ctx: &Ctx) -> Result<Gallery, Failure> {
    Ok(match &ctx.images_dir {
        Some(dir) => Gallery::open(dir),
        None => Gallery::from_env()?,
    })
}

impl From<GalleryError> for Failure {
    fn from(e: GalleryError) -> Self {
        let hint = match &e {
            GalleryError::NumberTaken { owner_title, number, .. } => {
                let who = if owner_title.is_empty() { "another picture".to_owned() } else { format!("{owner_title:?}") };
                format!("number {number} is used by {who}; use `pinshuo image swap` to exchange the two")
            }
            GalleryError::Duplicate { number, title, .. } => {
                let who = if title.is_empty() { String::new() } else { format!(" {title:?}") };
                format!("that picture is already in the gallery as number {number}{who}")
            }
            other => other.to_string(),
        };
        Failure(hint)
    }
}

/// Finds a picture by number (1 to 4 digits) or by id.
fn find(gallery: &Gallery, reference: &str) -> Result<Picture, Failure> {
    let is_number = !reference.is_empty() && reference.len() <= 4 && reference.bytes().all(|b| b.is_ascii_digit());
    let found = if is_number { gallery.by_number(reference.parse().unwrap_or(0)) } else { gallery.get(reference) };
    found.map_err(|e| match e {
        GalleryError::NoSuchPicture => Failure(format!("no picture {reference:?}; see `pinshuo image list`")),
        other => other.into(),
    })
}

fn row(gallery: &Gallery, p: &Picture) -> Value {
    json!({
        "id": p.id,
        "number": p.number,
        "title": p.title,
        "keywords": p.keywords.iter().map(|k| json!({"word": k.text, "spec": k.spec(), "pinyin": k.pinyin, "initials": k.initials})).collect::<Vec<_>>(),
        "kind": p.kind.extension(),
        "bytes": p.bytes,
        "width": p.width,
        "height": p.height,
        "created": p.created,
        "uses": p.uses,
        "last_used": p.last_used,
        "path": gallery.file_path(p).display().to_string(),
        "thumbnail": gallery.thumbnail_path(p).display().to_string(),
    })
}

fn line(p: &Picture) -> String {
    let title = if p.title.is_empty() { "-" } else { &p.title };
    let keywords = if p.keywords.is_empty() { "-".to_owned() } else { p.keywords.iter().map(|k| k.spec()).collect::<Vec<_>>().join(",") };
    format!("#{}\t{}\t{}\t{}x{} {}\t{}", p.number, p.id, title, p.width, p.height, p.kind.extension(), keywords)
}

pub fn run(ctx: &Ctx, cmd: ImageCommand) -> Output {
    let gallery = gallery(ctx)?;
    match cmd {
        ImageCommand::Path => {
            let path = gallery.dir().display().to_string();
            Ok((json!({"path": path, "exists": gallery.dir().is_dir()}), path))
        }
        ImageCommand::List { keyword } => {
            let mut pictures = gallery.list()?;
            if let Some(word) = keyword.as_deref() {
                pictures.retain(|p| p.keywords.iter().any(|k| k.matches_text(word)));
            }
            let text = if pictures.is_empty() { "no pictures".to_owned() } else { pictures.iter().map(line).collect::<Vec<_>>().join("\n") };
            Ok((json!({"pictures": pictures.iter().map(|p| row(&gallery, p)).collect::<Vec<_>>()}), text))
        }
        ImageCommand::Add { files, title, keywords, number } => {
            if files.len() > 1 && (title.is_some() || !keywords.is_empty() || number.is_some()) {
                return Err(Failure("--title, --keyword and --number go with a single file; add several files first, then edit each".into()));
            }
            // The details are checked first, so a bad keyword does not leave a picture without them.
            let edit = Edit { title, number, keywords: if keywords.is_empty() { None } else { Some(keywords) } };
            let mut added: Vec<Picture> = Vec::new();
            let mut refused: Vec<(PathBuf, &'static str, String)> = Vec::new();
            for file in files {
                match gallery.add_file(&file) {
                    Ok(picture) => {
                        let picture = if edit.title.is_some() || edit.number.is_some() || edit.keywords.is_some() {
                            match gallery.edit(&picture.id, &edit) {
                                Ok(p) => p,
                                Err(e) => {
                                    // Do not keep a picture the person asked to be filed differently.
                                    let _ = gallery.remove(&picture.id);
                                    return Err(e.into());
                                }
                            }
                        } else {
                            picture
                        };
                        added.push(picture);
                    }
                    Err(e) => {
                        let code = e.code();
                        refused.push((file, code, Failure::from(e).0));
                    }
                }
            }
            let mut text: Vec<String> = added.iter().map(|p| format!("added {}", line(p))).collect();
            for (file, _, message) in &refused {
                text.push(format!("refused {}: {message}", file.display()));
            }
            let value = json!({
                "added": added.iter().map(|p| row(&gallery, p)).collect::<Vec<_>>(),
                "refused": refused.iter().map(|(f, code, message)| json!({"file": f.display().to_string(), "reason": code, "message": message})).collect::<Vec<_>>(),
            });
            if added.is_empty() {
                return Err(Failure(text.join("\n")));
            }
            Ok((value, text.join("\n")))
        }
        ImageCommand::Edit { picture, title, number, keywords, no_keywords, add_keywords, remove_keywords } => {
            let current = find(&gallery, &picture)?;
            let new_keywords = if no_keywords {
                Some(Vec::new())
            } else if !keywords.is_empty() {
                Some(keywords)
            } else if !add_keywords.is_empty() || !remove_keywords.is_empty() {
                let mut specs: Vec<String> = current
                    .keywords
                    .iter()
                    .filter(|k| !remove_keywords.iter().any(|r| k.matches_text(r.trim())))
                    .map(|k| k.spec())
                    .collect();
                specs.extend(add_keywords);
                Some(specs)
            } else {
                None
            };
            if title.is_none() && number.is_none() && new_keywords.is_none() {
                return Err(Failure("nothing to change: give --title, --number or a keyword option".into()));
            }
            let updated = gallery.edit(&current.id, &Edit { title, number, keywords: new_keywords })?;
            Ok((row_json(&gallery, &updated), format!("updated {}", line(&updated))))
        }
        ImageCommand::Swap { a, b } => {
            let (pa, pb) = (find(&gallery, &a)?, find(&gallery, &b)?);
            gallery.swap_numbers(&pa.id, &pb.id)?;
            Ok((json!({"swapped": [pa.number, pb.number]}), format!("#{} and #{} exchanged numbers", pa.number, pb.number)))
        }
        ImageCommand::Rm { pictures } => {
            // Everything is looked up before anything is deleted, so one wrong name deletes nothing.
            let found = pictures.iter().map(|p| find(&gallery, p)).collect::<Result<Vec<_>, _>>()?;
            for p in &found {
                gallery.remove(&p.id)?;
            }
            let text = found.iter().map(|p| format!("removed #{}", p.number)).collect::<Vec<_>>().join("\n");
            Ok((json!({"removed": found.iter().map(|p| json!({"id": p.id, "number": p.number})).collect::<Vec<_>>()}), text))
        }
    }
}

fn row_json(gallery: &Gallery, p: &Picture) -> Value {
    json!({"picture": row(gallery, p)})
}
