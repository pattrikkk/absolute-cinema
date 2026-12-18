// SPDX-License-Identifier: GPL-3.0-only
//! HTML/DOM host functions behind the plugins' cheerio polyfill. Same contract
//! as Nuvio's DomBridge (documents and elements are opaque string ids).

use scraper::{ElementRef, Html, Selector};

const MAX_DOCUMENTS: usize = 8;

pub const NONE: &str = "__NONE__";
pub const UNDEFINED: &str = "__UNDEFINED__";

#[derive(Default)]
pub struct Dom {
    docs: Vec<(u64, Html)>,
    elements: Vec<(u64, ego_tree::NodeId)>,
    next_doc: u64,
}

impl Dom {
    pub fn load(&mut self, html: &str) -> String {
        let id = self.next_doc;
        self.next_doc += 1;
        self.docs.push((id, Html::parse_document(html)));
        if self.docs.len() > MAX_DOCUMENTS {
            let (evicted, _) = self.docs.remove(0);
            self.elements.retain(|(d, _)| *d != evicted);
        }
        format!("doc_{id}")
    }

    fn doc(&self, doc_id: &str) -> Option<(u64, &Html)> {
        let id: u64 = doc_id.strip_prefix("doc_")?.parse().ok()?;
        self.docs.iter().find(|(d, _)| *d == id).map(|(d, h)| (*d, h))
    }

    fn element<'a>(&'a self, element_id: &str) -> Option<ElementRef<'a>> {
        let idx: usize = element_id.strip_prefix('e')?.parse().ok()?;
        let (doc, node) = *self.elements.get(idx)?;
        let (_, html) = self.docs.iter().find(|(d, _)| *d == doc)?;
        ElementRef::wrap(html.tree.get(node)?)
    }

    fn register(&mut self, doc: u64, nodes: Vec<ego_tree::NodeId>) -> String {
        let ids: Vec<String> = nodes
            .into_iter()
            .map(|n| {
                self.elements.push((doc, n));
                format!("\"e{}\"", self.elements.len() - 1)
            })
            .collect();
        format!("[{}]", ids.join(","))
    }

    pub fn select(&mut self, doc_id: &str, selector: &str) -> String {
        let Some((doc, html)) = self.doc(doc_id) else { return "[]".into() };
        let nodes = match_selector(selector, |sel| html.select(sel).collect());
        self.register(doc, nodes)
    }

    pub fn find(&mut self, element_id: &str, selector: &str) -> String {
        let Some(el) = self.element(element_id) else { return "[]".into() };
        let doc = self.doc_of(element_id);
        let nodes = match_selector(selector, |sel| el.select(sel).collect());
        self.register(doc, nodes)
    }

    fn doc_of(&self, element_id: &str) -> u64 {
        element_id
            .strip_prefix('e')
            .and_then(|i| i.parse::<usize>().ok())
            .and_then(|i| self.elements.get(i))
            .map(|(d, _)| *d)
            .unwrap_or(0)
    }

    pub fn text(&self, ids_csv: &str) -> String {
        ids_csv
            .split(',')
            .filter_map(|id| self.element(id))
            .map(|el| normalized_text(&el))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn html(&self, doc_id: &str, element_id: &str) -> String {
        if element_id.is_empty() {
            return self.doc(doc_id).map(|(_, h)| h.html()).unwrap_or_default();
        }
        self.element(element_id).map(|e| e.inner_html()).unwrap_or_default()
    }

    pub fn attr(&self, element_id: &str, name: &str) -> String {
        match self.element(element_id).and_then(|e| e.value().attr(name)) {
            Some(v) if !v.is_empty() => v.to_string(),
            _ => UNDEFINED.into(),
        }
    }

    pub fn sibling(&mut self, element_id: &str, next: bool) -> String {
        let Some(el) = self.element(element_id) else { return NONE.into() };
        let found = if next {
            el.next_siblings().find_map(ElementRef::wrap)
        } else {
            el.prev_siblings().find_map(ElementRef::wrap)
        };
        let Some(sib) = found.map(|s| s.id()) else { return NONE.into() };
        let doc = self.doc_of(element_id);
        self.elements.push((doc, sib));
        format!("e{}", self.elements.len() - 1)
    }
}

/// jsoup (used by Nuvio) supports `:contains(text)`, the CSS selector engine here
/// does not. A trailing `:contains(...)` is applied as a text filter instead.
fn match_selector<'a>(
    selector: &str,
    run: impl FnOnce(&Selector) -> Vec<ElementRef<'a>>,
) -> Vec<ego_tree::NodeId> {
    let (css, needle) = split_contains(selector);
    let Ok(sel) = Selector::parse(if css.trim().is_empty() { "*" } else { css.trim() }) else {
        return Vec::new();
    };
    run(&sel)
        .into_iter()
        .filter(|e| match &needle {
            Some(n) => normalized_text(e).to_lowercase().contains(&n.to_lowercase()),
            None => true,
        })
        .map(|e| e.id())
        .collect()
}

fn split_contains(selector: &str) -> (String, Option<String>) {
    if let Some(pos) = selector.rfind(":contains(") {
        let rest = &selector[pos + ":contains(".len()..];
        if let Some(end) = rest.rfind(')') {
            if rest[end + 1..].trim().is_empty() {
                let needle = rest[..end].trim().trim_matches(['"', '\'']).to_string();
                return (selector[..pos].to_string(), Some(needle));
            }
        }
    }
    (selector.to_string(), None)
}

fn normalized_text(el: &ElementRef) -> String {
    let joined: String = el.text().collect();
    joined.split_whitespace().collect::<Vec<_>>().join(" ")
}
