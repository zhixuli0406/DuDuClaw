//! Complete Live Canvas documents. Stored, sanitized HTML belongs only in the body.

/// Keep byte-identical to the legacy dashboard fallback policy.
pub const CANVAS_CSP: &str = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'";

/// Zero-specificity defaults: employee styles always take precedence.
pub const CANVAS_BASE_CSS: &str = r#"
  :where(:root) { color-scheme: light dark; }
  :where(*) { box-sizing: border-box; }
  :where(body) {
    margin: 16px;
    font-family: ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif;
    font-size: 15px;
    line-height: 1.65;
    color: #292524;
    background: #fafaf9;
    word-break: break-word;
    overflow-wrap: anywhere;
  }
  :where(h1, h2, h3, h4) { line-height: 1.25; margin: 1.5em 0 .6em; }
  :where(h1) { font-size: 2em; }
  :where(h2) { font-size: 1.5em; }
  :where(h3) { font-size: 1.25em; }
  :where(h4) { font-size: 1.1em; }
  :where(p, ul, ol, dl) { margin: 0 0 1em; }
  :where(ul, ol) { padding-left: 1.75em; }
  :where(dd) { margin-left: 1.75em; }
  :where(li) { margin: .25em 0; }
  :where(img, svg) { max-width: 100%; height: auto; }
  :where(pre) { overflow-x: auto; padding: 12px; border-radius: 8px; background: rgba(120,113,108,.12); }
  :where(code) { font-family: ui-monospace, SFMono-Regular, Consolas, monospace; font-size: .9em; padding: .15em .3em; border-radius: 4px; background: rgba(120,113,108,.12); }
  :where(pre code) { padding: 0; background: transparent; }
  :where(table) { border-collapse: collapse; max-width: 100%; display: block; overflow-x: auto; margin: 1em 0; }
  :where(th, td) { border: 1px solid #d6d3d1; padding: 6px 10px; text-align: left; }
  :where(th) { background: #e7e5e4; }
  :where(tbody tr:nth-child(even)) { background: rgba(120,113,108,.06); }
  :where(caption) { text-align: left; font-weight: 600; padding: .5em 0; }
  :where(blockquote) { margin: 1em 0; padding: .5em 1em; border-left: 4px solid #d6d3d1; color: #57534e; }
  :where(hr) { border: 0; border-top: 1px solid #d6d3d1; margin: 1.5em 0; }
  :where(a) { color: #d97706; }
  @media (prefers-color-scheme: dark) {
    :where(body) { color: #e7e5e4; background: #1c1917; }
    :where(th, td, blockquote, hr) { border-color: #44403c; }
    :where(th) { background: #292524; }
    :where(tbody tr:nth-child(even)) { background: rgba(168,162,158,.08); }
    :where(pre, code) { background: rgba(168,162,158,.12); }
    :where(pre code) { background: transparent; }
    :where(blockquote) { color: #a8a29e; }
    :where(a) { color: #fbbf24; }
  }
"#;

/// Build the entire trusted head before inserting any stored HTML.
/// Callers must use an iframe with an empty sandbox; this is not a sanitizer.
pub fn canvas_document(sanitized_html: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_CSP}\"><style>{CANVAS_BASE_CSS}</style></head><body>{sanitized_html}</body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use scraper::{Html, Selector};

    #[test]
    fn canvas_doc_contains_policy_base_style_and_saved_body() {
        let saved = "<style data-ddc-canvas>.ddc-canvas h1{color:red;}</style><div class=\"ddc-canvas\"><h1>週報 🐾</h1></div>";
        let document = canvas_document(saved);
        let parsed = Html::parse_document(&document);
        let meta = Selector::parse("head > meta[http-equiv]").unwrap();
        assert_eq!(parsed.select(&meta).next().unwrap().value().attr("content"), Some(CANVAS_CSP));
        let style = Selector::parse("head > style").unwrap();
        assert_eq!(parsed.select(&style).next().unwrap().inner_html(), CANVAS_BASE_CSS);
        assert!(document.ends_with(&format!("<body>{saved}</body></html>")));
    }

    #[test]
    fn canvas_doc_csp_matches_legacy_fallback_byte_for_byte() {
        let expected = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'";
        assert_eq!(CANVAS_CSP.as_bytes(), expected.as_bytes());
        let fallback = include_str!("../../../web/src/lib/canvas-doc.ts");
        assert!(fallback.contains(&format!("\"{CANVAS_CSP}\"")));
    }

    #[test]
    fn canvas_doc_stored_html_cannot_break_out_of_trusted_head() {
        let trusted_prefix = canvas_document("");
        let trusted_head = trusted_prefix.split_once("<body>").unwrap().0;
        for saved in [
            "</head><p>body</p>",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src *\"><p>body</p>",
            "</style></head><meta http-equiv=\"Content-Security-Policy\" content=\"default-src *\"><p>body</p>",
        ] {
            let document = canvas_document(saved);
            assert!(document.starts_with(trusted_head));
            let parsed = Html::parse_document(&document);
            let meta = Selector::parse("head > meta[http-equiv]").unwrap();
            let policies: Vec<_> = parsed.select(&meta).collect();
            assert_eq!(policies.len(), 1);
            assert_eq!(policies[0].value().attr("content"), Some(CANVAS_CSP));
            let style = Selector::parse("head > style").unwrap();
            assert_eq!(parsed.select(&style).next().unwrap().inner_html(), CANVAS_BASE_CSS);
        }
    }
}
