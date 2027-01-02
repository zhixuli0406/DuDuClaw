//! Export offline predictions for the RM-107 comparator. Only corpus text,
//! display titles, document IDs, and query strings enter the search pipeline.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::time::Instant;

use duduclaw_knowledge::acl::{HumanCtx, Narrowing, effective_collections};
use duduclaw_knowledge::embed::{NoEmbedder, vector_cache::VectorCache};
use duduclaw_knowledge::extract::{Format, extract};
use duduclaw_knowledge::limits::KnowledgeConfig;
use duduclaw_knowledge::relevance::SearchSettings;
use duduclaw_knowledge::sources::{Added, NewSource, SourceKind, add_source};
use duduclaw_knowledge::store::{NewCollection, create_collection};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Document {
    doc_id: String,
    title: String,
    content: String,
}

#[derive(Deserialize)]
struct Question {
    question_id: String,
    query: String,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [documents, questions, baseline, candidate] = args.as_slice() else {
        return Err(
            "usage: retrieval_predictions DOCUMENTS QUESTIONS BASELINE_OUT CANDIDATE_OUT".into(),
        );
    };
    let mut conn = duduclaw_knowledge::schema::open_in_memory()?;
    let cfg = KnowledgeConfig::default();
    let collection = create_collection(
        &mut conn,
        &NewCollection {
            name: "eval".into(),
            ..Default::default()
        },
        "eval",
        &cfg,
    )?;
    let mut source_ids = HashMap::new();
    for line in BufReader::new(File::open(documents)?).lines() {
        let doc: Document = serde_json::from_str(&line?)?;
        let bytes = doc.content.as_bytes();
        let format = Format::Txt;
        let source = NewSource {
            collection_id: collection.id.clone(),
            kind: SourceKind::Paste,
            title: doc.title,
            original_name: None,
            url: None,
            format,
            blob_sha256: duduclaw_knowledge::sha256_hex(bytes),
            bytes: bytes.len() as u64,
            origin: json!({}),
            created_by: "eval".into(),
        };
        let Added::New(source) = add_source(&mut conn, &source, &cfg)? else {
            return Err(format!("duplicate content for document {}", doc.doc_id).into());
        };
        let extracted = extract(format, bytes, cfg.max_source_chars)
            .map_err(|error| format!("extraction failed: {}", error.code))?;
        let prepared = duduclaw_knowledge::chunk::prepare(format, extracted.segments);
        duduclaw_knowledge::index::write_index(
            &mut conn,
            &source.id,
            &prepared,
            &extracted.warnings,
            &extracted.extractor_version,
            &|_| false,
            &cfg,
        )?;
        source_ids.insert(source.id, doc.doc_id);
    }
    let allowed = effective_collections(
        &conn,
        &HumanCtx::dashboard("eval", None, false),
        None,
        &Narrowing::default(),
    )?;
    let cache = VectorCache::default();
    let mut before = BufWriter::new(File::create(baseline)?);
    let mut after = BufWriter::new(File::create(candidate)?);
    let mut count = 0;
    for line in BufReader::new(File::open(questions)?).lines() {
        let question: Question = serde_json::from_str(&line?)?;
        for (settings, writer) in [
            (
                SearchSettings {
                    rerank_enabled: false,
                    abstention_enabled: false,
                    ..cfg.search
                },
                &mut before,
            ),
            (cfg.search, &mut after),
        ] {
            let start = Instant::now();
            let result = duduclaw_knowledge::search::search_with_settings(
                &conn,
                &allowed,
                &question.query,
                10,
                &NoEmbedder,
                &cache,
                settings,
                None,
            )?;
            let retrieved_doc_ids: Vec<_> = result
                .hits
                .iter()
                .map(|h| &source_ids[&h.source_id])
                .collect();
            let row = json!({
                "question_id": question.question_id,
                "retrieved_doc_ids": retrieved_doc_ids,
                "latency_ms": start.elapsed().as_secs_f64() * 1000.0,
                "relevance": result.relevance,
            });
            writeln!(writer, "{row}")?;
        }
        count += 1;
    }
    before.flush()?;
    after.flush()?;
    eprintln!(
        "Indexed {} documents; searched {count} queries in both configurations.",
        source_ids.len()
    );
    Ok(())
}
