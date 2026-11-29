//! Web pages saved as documents.

use super::*;

impl App {
    /// The address the front tab was saved from, if it's a web page.
    pub(super) fn active(&self) -> Option<PathBuf> {
        self.tabs.get(self.active?).cloned()
    }

    /// Opens a web page as a document: the saved copy if there is one,
    /// else downloads it.
    pub(super) fn open_page(&mut self, window: &AppWindow, uri: &str) {
        let (page, fragment) = uri.split_once('#').unwrap_or((uri, ""));
        let Some(url) = web::address(page) else {
            return;
        };
        if let Some(article) = laws::anchor_article(fragment) {
            self.pending_article = Some((None, Some(url.clone()), article));
        }
        let saved = config::data_dir().and_then(|d| web::saved(&d.join("pages"), &url));
        match saved {
            Some(pdf) => self.open_path(window, pdf),
            None => {
                self.flash(window, &tr("Downloading page…"));
                let source = web::Source {
                    url,
                    revoked: self.config.show_revoked,
                };
                crate::load_page(window, source, None);
            }
        }
    }

    /// Opens `path` again after it was rewritten.
    pub(super) fn reopen(&mut self, window: &AppWindow, path: PathBuf) {
        self.viewer.forget(&path);
        self.open_path(window, path);
    }

    /// Where the front tab was saved from, if it's a web page.
    pub(super) fn active_source(&self) -> Option<web::Source> {
        web::source_of(&self.active()?)
    }

    /// A page downloaded (or read again from disk): keep it and typeset it
    /// into the pages folder.
    pub fn page_loaded(
        &mut self,
        window: &AppWindow,
        source: web::Source,
        result: Result<(Article, Vec<u8>), String>,
    ) {
        let (article, html) = match result {
            Ok(page) => page,
            Err(err) => {
                self.flash(window, &trf("Couldn't download the page: {}", &[&err]));
                return;
            }
        };
        let Some(pages) = config::data_dir().map(|d| d.join("pages")) else {
            self.flash(window, &tr("No data folder to save the page in"));
            return;
        };
        let (dir, pdf) = web::target(&pages, &source.url, &article.title);
        if let Err(err) = web::save(&dir, &source, &html) {
            self.flash(window, &trf("Couldn't save the page: {}", &[&err]));
            return;
        }
        self.viewer.typeset(article, source.url, pdf);
    }

    /// Laws matching a shortcut typed in the palette: "cf 37" (a shortcut
    /// and maybe an article) or "8112" (a saved law's number).
    pub(super) fn law_entries(&self, query: &str) -> Vec<Entry> {
        let Some(q) = laws::law_query(query) else {
            return Vec::new();
        };
        let title = |name: &str| match q.article {
            Some(a) => trf("{}, art. {}", &[&name, &a]),
            None => name.to_owned(),
        };
        let pages = config::data_dir().map(|d| d.join("pages"));
        if q.is_number() {
            let dotted = laws::dotted(&q.key);
            let mut docs: Vec<PathBuf> = self
                .viewer
                .store
                .recent
                .iter()
                .map(|r| r.path.clone())
                .collect();
            docs.extend(self.tabs.iter().cloned());
            if let Some(dir) = &pages {
                docs.extend(saved_page_pdfs(dir));
            }
            let mut seen: Vec<PathBuf> = Vec::new();
            return docs
                .into_iter()
                .filter(|d| {
                    let name = file_name(d);
                    let words: Vec<&str> = name
                        .split(|c: char| !c.is_alphanumeric() && c != '.')
                        .collect();
                    words.iter().any(|w| *w == dotted || *w == q.key)
                })
                .filter(|d| {
                    let new = !seen.iter().any(|s| same_file(s, d));
                    if new {
                        seen.push(d.clone());
                    }
                    new
                })
                .take(3)
                .map(|d| Entry {
                    title: title(&file_name(&d)),
                    detail: q.key.clone(),
                    target: Target::Law {
                        path: Some(d),
                        url: None,
                        article: q.article,
                    },
                    keys: String::new(),
                })
                .collect();
        }
        let (name, url) = match self
            .config
            .aliases
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&q.key))
        {
            Some((key, url)) => (key.to_uppercase(), web::address(url)),
            None => match laws::alias(&q.key) {
                Some((name, url)) => (name.to_owned(), Some(url)),
                None => return Vec::new(),
            },
        };
        let Some(url) = url else {
            return Vec::new();
        };
        let path = pages.and_then(|p| web::saved(&p, &url));
        vec![Entry {
            title: title(&name),
            detail: if path.is_some() {
                q.key.clone()
            } else {
                tr("downloads from planalto.gov.br")
            },
            target: Target::Law {
                path,
                url: Some(url),
                article: q.article,
            },
            keys: String::new(),
        }]
    }

    /// Jumps to the article asked for, if its law is the open document.
    pub(super) fn show_pending_article(&mut self) {
        let Some((path, url, article)) = self.pending_article.clone() else {
            return;
        };
        let Some(open) = self.active() else { return };
        let same = path.as_deref() == Some(&open)
            || url.is_some_and(|u| web::source_of(&open).is_some_and(|s| s.url == u));
        if same {
            self.pending_article = None;
            self.viewer.find_article(article);
        }
    }
}

fn saved_page_pdfs(pages_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(pages_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
            {
                out.push(path);
            }
        }
    }
    out
}
