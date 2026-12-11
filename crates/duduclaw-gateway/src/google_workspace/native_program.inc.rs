// Included independently below each credential owner and the legacy adapter.
// Never re-export this module or raw provider replies.
use crate::google_workspace::*;
use crate::google_workspace::native_call::{NativeCallTemplate, ParsedNativeArguments};
use serde_json::{Value, json};
const GMAIL_BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const CALENDAR_BASE: &str = "https://www.googleapis.com/calendar/v3";
const SHEETS_BASE: &str = "https://sheets.googleapis.com/v4/spreadsheets";
const FORMS_BASE: &str = "https://forms.googleapis.com/v1/forms";
const TASKS_BASE: &str = "https://tasks.googleapis.com/tasks/v1";
const DRIVE_BASE: &str = "https://www.googleapis.com/drive/v3/files";
const DOCS_BASE: &str = "https://docs.googleapis.com/v1/documents";
const SLIDES_BASE: &str = "https://slides.googleapis.com/v1/presentations";
const SHEETS_MAX_ROWS: usize = 200;
const FORMS_MAX_RESPONSES: usize = 50;
const TASKS_MAX_ITEMS: u32 = 100;
const DRIVE_MAX_FILES: u32 = 50;
const DOC_TEXT_MAX_CHARS: usize = 20_000;
const BODY_MAX_CHARS: usize = 8000;

pub(super) struct NativeStep<'a> {
    template: &'a NativeCallTemplate,
    method: reqwest::Method,
    url: String,
    query: Vec<(String, String)>,
    body: Option<Value>,
    if_match: Option<String>,
}
impl NativeStep<'_> {
    #[cfg(test)]
    pub(super) fn with_test_drive_request(mut self) -> Self {
        if let Ok((method, url)) = native_confirmation::TEST_DRIVE_REQUEST.try_with(Clone::clone) {
            self.method = method;
            self.url = url;
        }
        self
    }

    pub(super) fn is_drive_document_download(&self) -> bool {
        let ParsedNativeArguments::DriveRead { file } = self.template.parsed() else { return false; };
        self.method == reqwest::Method::GET && self.body.is_none() && self.if_match.is_none()
            && self.url == format!("{DRIVE_BASE}/{}", encode_path_component(&extract_drive_file_id(file)))
            && self.query == vec![("alt".to_owned(), "media".to_owned()), ("supportsAllDrives".to_owned(), "true".to_owned())]
    }

    pub(super) fn template(&self) -> &NativeCallTemplate {
        self.template
    }
    pub(super) fn method(&self) -> &reqwest::Method {
        &self.method
    }
    pub(super) fn url(&self) -> &str {
        &self.url
    }
    pub(super) fn query(&self) -> &[(String, String)] {
        &self.query
    }
    pub(super) fn if_match(&self) -> Option<&str> { self.if_match.as_deref() }
    pub(super) fn body(&self) -> Option<&Value> {
        self.body.as_ref()
    }
}
#[async_trait::async_trait]
pub(super) trait LocalIo: LocalRender + Send {
    async fn json(&mut self, step: NativeStep<'_>) -> Result<Value, GoogleApiError>;
    async fn text(&mut self, step: NativeStep<'_>) -> Result<String, GoogleApiError>;
    async fn confirm(&mut self, template: &NativeCallTemplate, snapshot: &Value, recipients: &[String]) -> Result<(), GoogleApiError> {
        template.confirmation().map_err(confirmation_error)?.confirm(template.tool(), snapshot, recipients).await.map_err(confirmation_error)
    }
    // Legacy adapters deliberately refuse binary downloads by default.
    fn supports_drive_documents(&self) -> bool { false }
    async fn bytes(&mut self, _step: NativeStep<'_>) -> Result<Vec<u8>, GoogleApiError> {
        Err(self.refuse())
    }
    async fn extract_document(&mut self, bytes: Vec<u8>, format: duduclaw_parse_worker::worker::ContentFormat)
        -> Result<String, duduclaw_parse_worker::worker::ParseError> {
        drive_document::extract(bytes, format).await
    }
    fn checkpoint(&mut self) -> Result<(), GoogleApiError>;
    fn reject_derived(&mut self, candidate: &str) -> Result<(), GoogleApiError>;
    fn sanitize(&self, value: &str) -> String;
    fn closed(&self) -> bool;
}
pub(super) trait LocalRender {
    fn inspect_curated(&mut self, value: &Value) -> Result<(), GoogleApiError>;
    fn refuse(&mut self) -> GoogleApiError;
}
async fn google_request<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    method: reqwest::Method,
    url: &str,
    query: &[(&str, String)],
    body: Option<&Value>,
) -> Result<Value, GoogleApiError> {
    io.checkpoint()?;
    if let Ok(context) = template.confirmation() { context.current().map_err(confirmation_error)?; }
    let step = NativeStep {
        template,
        method,
        url: url.to_owned(),
        query: query
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        body: body.cloned(),
        if_match: None,
    };
    let result = io.json(step).await;
    io.checkpoint()?;
    result
}
async fn google_request_text<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    method: reqwest::Method,
    url: &str,
    query: &[(&str, String)],
) -> Result<String, GoogleApiError> {
    io.checkpoint()?;
    if let Ok(context) = template.confirmation() { context.current().map_err(confirmation_error)?; }
    let step = NativeStep {
        template,
        method,
        url: url.to_owned(),
        query: query
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        body: None,
        if_match: None,
    };
    let result = io.text(step).await;
    io.checkpoint()?;
    result
}
pub(super) async fn chat_spaces<I: LocalIo>(io: &mut I, template: &NativeCallTemplate, args: &chat_read::SpacesArgs) -> Result<Value, GoogleApiError> {
    let mut query = vec![("pageSize", args.limit.to_string())];
    if let Some(filter) = &args.filter { query.push(("filter", filter.clone())); }
    let data = google_request(io, template, reqwest::Method::GET, chat_read::SPACES_ENDPOINT, &query, None)
        .await.map_err(chat_error)?;
    let mut result = chat_read::spaces_response(&data, args.limit);
    sanitize_chat(&mut result, io);
    Ok(result)
}
pub(super) async fn chat_messages<I: LocalIo>(io: &mut I, template: &NativeCallTemplate, args: &chat_read::MessagesArgs) -> Result<Value, GoogleApiError> {
    let mut query = vec![("pageSize", args.limit.to_string()), ("orderBy", "createTime desc".into())];
    if let Some(filter) = &args.filter { query.push(("filter", filter.clone())); }
    let endpoint = chat_read::messages_endpoint(&args.space).map_err(|message| GoogleApiError::Api {
        status: 400,
        message,
    })?;
    let data = google_request(io, template, reqwest::Method::GET, &endpoint, &query, None)
        .await.map_err(chat_error)?;
    let mut result = chat_read::messages_response(&data, args);
    sanitize_chat(&mut result, io);
    Ok(result)
}
fn sanitize_chat<I: LocalIo>(value: &mut Value, io: &I) {
    match value {
        Value::String(text) => *text = io.sanitize(&duduclaw_security::one_time_credential::strip_one_time_credentials(text).text),
        Value::Array(rows) => rows.iter_mut().for_each(|v| sanitize_chat(v, io)),
        Value::Object(fields) => fields.values_mut().for_each(|v| sanitize_chat(v, io)),
        _ => {},
    }
}
fn chat_error(error: GoogleApiError) -> GoogleApiError {
    let unauthorized = matches!(&error, GoogleApiError::Unauthorized);
    let (kind, status) = match error {
        GoogleApiError::Forbidden(_) => ("forbidden", 403),
        GoogleApiError::Unauthorized => ("unauthorized", 401),
        GoogleApiError::Auth(_) => ("auth", 403),
        GoogleApiError::RateLimited => ("rate_limited", 429),
        GoogleApiError::Api { status, .. } => ("api", status),
        GoogleApiError::Http(_) => ("transport", 503),
    };
    tracing::warn!(kind, status, "Google Chat read failed");
    let status = if unauthorized { 403 } else { status };
    GoogleApiError::Forbidden(chat_read::api_error_text(status, crate::trigger_route::texts::Lang::ZhTw).to_owned())
}
fn render_chat<I: LocalRender>(value: &Value, io: &mut I) -> Value {
    if let Err(error) = io.inspect_curated(value) { return tool_error(&error.to_string()); }
    match chat_read::scanned_envelope(value) {
        Ok(block) => tool_text(&block),
        Err(()) => tool_error("not available"),
    }
}
pub(super) async fn gmail_search<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    query: &str,
    max_results: u32,
) -> Result<GmailSearchResult, GoogleApiError> {
    let n = clamp(max_results, 1, 25);
    let list = google_request(
        io,
        template,
        reqwest::Method::GET,
        &format!("{GMAIL_BASE}/messages"),
        &[("q", query.to_string()), ("maxResults", n.to_string())],
        None,
    )
    .await?;

    let ids: Vec<(String, String)> = list
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    let id = m.get("id")?.as_str()?.to_string();
                    let tid = m
                        .get("threadId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    Some((id, tid))
                })
                .collect()
        })
        .unwrap_or_default();

    if io.closed() && ids.len() > 25 {
        return Err(io.refuse());
    }
    let mut messages = Vec::with_capacity(ids.len());
    for (id, thread_id) in ids {
        io.reject_derived(&id)?;
        if io.closed() && !crate::google_workspace::native_call::safe_gmail_component(&id) {
            return Err(io.refuse());
        }
        let meta = google_request(
            io,
            template,
            reqwest::Method::GET,
            &format!("{GMAIL_BASE}/messages/{id}"),
            &[
                ("format", "metadata".to_string()),
                ("metadataHeaders", "From".to_string()),
                ("metadataHeaders", "Subject".to_string()),
                ("metadataHeaders", "Date".to_string()),
            ],
            None,
        )
        .await?;

        let headers = meta
            .get("payload")
            .and_then(|p| p.get("headers"))
            .cloned()
            .unwrap_or(Value::Null);

        messages.push(GmailMessageMeta {
            id,
            thread_id,
            from: duduclaw_security::one_time_credential::strip_one_time_credentials(&header_value(&headers, "From").unwrap_or_default()).text,
            subject: duduclaw_security::one_time_credential::strip_one_time_credentials(&header_value(&headers, "Subject").unwrap_or_default()).text,
            date: header_value(&headers, "Date").unwrap_or_default(),
            snippet: meta
                .get("snippet")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
        });
        if let Some(message) = messages.last_mut() {
            message.snippet = duduclaw_security::one_time_credential::strip_one_time_credentials(&message.snippet).text;
        }
    }

    Ok(GmailSearchResult {
        count: messages.len(),
        messages,
    })
}

pub(super) async fn gmail_read<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    message_id: &str,
) -> Result<GmailReadResult, GoogleApiError> {
    let msg = google_request(
        io,
        template,
        reqwest::Method::GET,
        &format!("{GMAIL_BASE}/messages/{message_id}"),
        &[("format", "full".to_string())],
        None,
    )
    .await?;

    let payload = msg.get("payload").cloned().unwrap_or(Value::Null);
    let headers = payload.get("headers").cloned().unwrap_or(Value::Null);

    let body_raw = io.sanitize(&extract_message_body(&payload));
    let truncated_body = duduclaw_core::truncate_chars(&body_raw, BODY_MAX_CHARS);
    let body_truncated = truncated_body.chars().count() < body_raw.chars().count();
    let body = duduclaw_security::one_time_credential::strip_one_time_credentials(&truncated_body).text;
    let attachments = collect_attachments(&payload);

    Ok(GmailReadResult {
        id: message_id.to_string(),
        thread_id: msg
            .get("threadId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        from: duduclaw_security::one_time_credential::strip_one_time_credentials(&header_value(&headers, "From").unwrap_or_default()).text,
        to: duduclaw_security::one_time_credential::strip_one_time_credentials(&header_value(&headers, "To").unwrap_or_default()).text,
        subject: duduclaw_security::one_time_credential::strip_one_time_credentials(&header_value(&headers, "Subject").unwrap_or_default()).text,
        date: header_value(&headers, "Date").unwrap_or_default(),
        snippet: duduclaw_security::one_time_credential::strip_one_time_credentials(&msg
            .get("snippet")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string()).text,
        body,
        body_truncated,
        attachments,
    })
}

pub(super) async fn gmail_create_draft<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    to: &str,
    subject: &str,
    body_text: &str,
    cc: Option<&str>,
) -> Result<GmailDraftResult, GoogleApiError> {
    gmail_draft_with_reply(io, template, to, subject, body_text, cc, None, None, None).await
}

async fn gmail_draft_with_reply<I: LocalIo>(
    io: &mut I, template: &NativeCallTemplate, to: &str, subject: &str, body_text: &str,
    cc: Option<&str>, thread_id: Option<&str>, in_reply_to: Option<&str>, references: Option<&str>,
) -> Result<GmailDraftResult, GoogleApiError> {
    crate::google_workspace::native_call::validate_draft_recipients(to, cc)
        .map_err(|message| GoogleApiError::Api { status: 400, message })?;
    let mut raw = build_rfc2822(to, subject, body_text, cc);
    if let (Some(reply), Some(refs)) = (in_reply_to, references) {
        raw = format!("In-Reply-To: {reply}\r\nReferences: {refs}\r\n{raw}");
    }
    let encoded = encode_raw_message(&raw);
    let mut payload = json!({ "message": { "raw": encoded } });
    if let Some(thread) = thread_id { payload["message"]["threadId"] = json!(thread); }

    let resp = google_request(
        io,
        template,
        reqwest::Method::POST,
        &format!("{GMAIL_BASE}/drafts"),
        &[],
        Some(&payload),
    )
    .await?;

    Ok(GmailDraftResult {
        draft_id: resp
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        message_id: resp
            .get("message")
            .and_then(|m| m.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        to: to.to_string(),
        subject: duduclaw_security::one_time_credential::strip_one_time_credentials(subject).text,
    })
}

pub(super) async fn calendar_list_events<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    time_min: Option<&str>,
    time_max: Option<&str>,
    max_results: u32,
) -> Result<CalendarEventsResult, GoogleApiError> {
    let n = clamp(max_results, 1, 50);
    let (a, b) = template.time_window();
    let (def_min, def_max) = (a.to_owned(), b.to_owned());
    let tmin = time_min.map(|s| s.to_string()).unwrap_or(def_min);
    let tmax = time_max.map(|s| s.to_string()).unwrap_or(def_max);

    let resp = google_request(
        io,
        template,
        reqwest::Method::GET,
        &format!("{CALENDAR_BASE}/calendars/primary/events"),
        &[
            ("singleEvents", "true".to_string()),
            ("orderBy", "startTime".to_string()),
            ("timeMin", tmin),
            ("timeMax", tmax),
            ("maxResults", n.to_string()),
        ],
        None,
    )
    .await?;

    let events: Vec<CalendarEvent> = resp
        .get("items")
        .and_then(|i| i.as_array())
        .map(|arr| arr.iter().map(parse_calendar_event).collect())
        .unwrap_or_default();

    Ok(CalendarEventsResult {
        count: events.len(),
        events,
    })
}

pub(super) async fn calendar_create_event<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    summary: &str,
    start_rfc3339: &str,
    end_rfc3339: &str,
    description: Option<&str>,
    attendees: Option<&[String]>,
    with_meet: bool,
) -> Result<CalendarCreateResult, GoogleApiError> {
    let mut body = json!({
        "summary": summary,
        "start": { "dateTime": start_rfc3339 },
        "end": { "dateTime": end_rfc3339 },
    });
    if let Some(d) = description {
        if !d.is_empty() {
            body["description"] = json!(d);
        }
    }
    if let Some(atts) = attendees {
        if !atts.is_empty() {
            body["attendees"] = Value::Array(atts.iter().map(|e| json!({ "email": e })).collect());
        }
    }

    let mut query: Vec<(&str, String)> = Vec::new();
    if with_meet {
        body["conferenceData"] = json!({
            "createRequest": {
                "requestId": template.meet_request_id().to_owned(),
                "conferenceSolutionKey": { "type": "hangoutsMeet" }
            }
        });
        query.push(("conferenceDataVersion", "1".to_string()));
    }

    let resp = google_request(
        io,
        template,
        reqwest::Method::POST,
        &format!("{CALENDAR_BASE}/calendars/primary/events"),
        &query,
        Some(&body),
    )
    .await?;

    // No event id back = no proof the event exists; never report success.
    let id = resp
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| GoogleApiError::Api {
            status: 502,
            message: "Google Calendar returned no event id; the event may not have been created. Check the calendar before retrying.".into(),
        })?
        .to_string();
    Ok(CalendarCreateResult {
        id,
        attendees_invited: resp
            .get("attendees")
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len),
        summary: resp
            .get("summary")
            .and_then(|v| v.as_str())
            .unwrap_or(summary)
            .to_string(),
        start: event_time(&resp, "start"),
        end: event_time(&resp, "end"),
        html_link: resp
            .get("htmlLink")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        meet_link: extract_meet_link(&resp),
    })
}

pub(super) async fn sheets_read<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    spreadsheet_id: &str,
    range: &str,
) -> Result<SheetsReadResult, GoogleApiError> {
    let id = extract_spreadsheet_id(spreadsheet_id);
    let url = format!(
        "{SHEETS_BASE}/{}/values/{}",
        encode_path_component(&id),
        encode_path_component(range)
    );
    let resp = google_request(io, template, reqwest::Method::GET, &url, &[], None).await?;

    let all_rows: Vec<Vec<String>> = resp
        .get("values")
        .and_then(|v| v.as_array())
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    row.as_array()
                        .map(|cells| cells.iter().map(cell_to_string).collect())
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();

    let rows_truncated = all_rows.len() > SHEETS_MAX_ROWS;
    let rows: Vec<Vec<String>> = all_rows.into_iter().take(SHEETS_MAX_ROWS).collect();

    Ok(SheetsReadResult {
        range: resp
            .get("range")
            .and_then(|v| v.as_str())
            .unwrap_or(range)
            .to_string(),
        row_count: rows.len(),
        rows_truncated,
        rows,
    })
}

pub(super) async fn sheets_append<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    spreadsheet_id: &str,
    range: &str,
    values: Vec<String>,
) -> Result<SheetsAppendResult, GoogleApiError> {
    let id = extract_spreadsheet_id(spreadsheet_id);
    let url = format!(
        "{SHEETS_BASE}/{}/values/{}:append",
        encode_path_component(&id),
        encode_path_component(range)
    );
    let body = json!({ "values": [values] });
    let resp = google_request(
        io,
        template,
        reqwest::Method::POST,
        &url,
        &[
            ("valueInputOption", "USER_ENTERED".to_string()),
            ("insertDataOption", "INSERT_ROWS".to_string()),
        ],
        Some(&body),
    )
    .await?;

    let updates = resp.get("updates").cloned().unwrap_or(Value::Null);
    Ok(SheetsAppendResult {
        updated_range: updates
            .get("updatedRange")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        updated_rows: updates.get("updatedRows").and_then(|v| v.as_u64()),
        updated_cells: updates.get("updatedCells").and_then(|v| v.as_u64()),
        note: None,
    })
}

pub(super) async fn forms_get<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    form_id: &str,
) -> Result<FormResult, GoogleApiError> {
    let id = extract_form_id(form_id);
    let url = format!("{FORMS_BASE}/{}", encode_path_component(&id));
    let resp = google_request(io, template, reqwest::Method::GET, &url, &[], None).await?;

    let info = resp.get("info").cloned().unwrap_or(Value::Null);
    let questions: Vec<FormQuestion> = resp
        .get("items")
        .and_then(|v| v.as_array())
        .map(|items| items.iter().filter_map(parse_form_item).collect())
        .unwrap_or_default();

    Ok(FormResult {
        form_id: resp
            .get("formId")
            .and_then(|v| v.as_str())
            .unwrap_or(&id)
            .to_string(),
        title: info
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        description: info
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        question_count: questions.len(),
        questions,
    })
}

pub(super) async fn forms_list_responses<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    form_id: &str,
) -> Result<FormResponsesResult, GoogleApiError> {
    let id = extract_form_id(form_id);
    let url = format!("{FORMS_BASE}/{}/responses", encode_path_component(&id));
    let resp = google_request(
        io,
        template,
        reqwest::Method::GET,
        &url,
        &[("pageSize", FORMS_MAX_RESPONSES.to_string())],
        None,
    )
    .await?;

    let all: Vec<&Value> = resp
        .get("responses")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    // A nextPageToken means Google has more than one page for us.
    let truncated = resp.get("nextPageToken").and_then(|v| v.as_str()).is_some();
    let responses: Vec<FormResponseEntry> = all
        .into_iter()
        .take(FORMS_MAX_RESPONSES)
        .map(parse_form_response)
        .collect();

    Ok(FormResponsesResult {
        form_id: id,
        count: responses.len(),
        truncated,
        responses,
    })
}

pub(super) async fn tasks_list_tasklists<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
) -> Result<TaskListsResult, GoogleApiError> {
    let url = format!("{TASKS_BASE}/users/@me/lists");
    let resp = google_request(
        io,
        template,
        reqwest::Method::GET,
        &url,
        &[("maxResults", "100".to_string())],
        None,
    )
    .await?;

    let lists: Vec<TaskListEntry> = resp
        .get("items")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|l| TaskListEntry {
                    id: str_field(l, "id"),
                    title: str_field(l, "title"),
                    updated: str_field(l, "updated"),
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(TaskListsResult {
        count: lists.len(),
        lists,
    })
}

pub(super) async fn tasks_list<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    task_list_id: &str,
    show_completed: bool,
    max_results: u32,
) -> Result<TasksResult, GoogleApiError> {
    let n = clamp(max_results, 1, TASKS_MAX_ITEMS);
    let url = format!(
        "{TASKS_BASE}/lists/{}/tasks",
        encode_path_component(task_list_id)
    );
    let mut query = vec![
        ("maxResults", n.to_string()),
        ("showCompleted", show_completed.to_string()),
    ];
    if show_completed {
        // Completed-and-hidden tasks stay invisible without this.
        query.push(("showHidden", "true".to_string()));
    }
    let resp = google_request(io, template, reqwest::Method::GET, &url, &query, None).await?;

    let tasks: Vec<TaskEntry> = resp
        .get("items")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(parse_task).collect())
        .unwrap_or_default();
    let truncated = resp.get("nextPageToken").and_then(|v| v.as_str()).is_some();

    Ok(TasksResult {
        task_list_id: task_list_id.to_string(),
        count: tasks.len(),
        truncated,
        tasks,
    })
}

pub(super) async fn tasks_create<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    task_list_id: &str,
    title: &str,
    notes: Option<&str>,
    due: Option<&str>,
) -> Result<TaskEntry, GoogleApiError> {
    let url = format!(
        "{TASKS_BASE}/lists/{}/tasks",
        encode_path_component(task_list_id)
    );
    let mut body = serde_json::Map::new();
    body.insert("title".into(), json!(title));
    if let Some(n) = notes.filter(|s| !s.trim().is_empty()) {
        body.insert("notes".into(), json!(n));
    }
    if let Some(d) = due.filter(|s| !s.trim().is_empty()) {
        body.insert("due".into(), json!(d));
    }
    let resp = google_request(
        io,
        template,
        reqwest::Method::POST,
        &url,
        &[],
        Some(&Value::Object(body)),
    )
    .await?;
    Ok(parse_task(&resp))
}

pub(super) async fn tasks_complete<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    task_list_id: &str,
    task_id: &str,
) -> Result<TaskEntry, GoogleApiError> {
    let url = format!(
        "{TASKS_BASE}/lists/{}/tasks/{}",
        encode_path_component(task_list_id),
        encode_path_component(task_id)
    );
    let body = json!({ "status": "completed" });
    let resp = google_request(io, template, reqwest::Method::PATCH, &url, &[], Some(&body)).await?;
    Ok(parse_task(&resp))
}

pub(super) async fn drive_search<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    query: &str,
    mime_type: Option<&str>,
    max_results: u32,
) -> Result<DriveSearchResult, GoogleApiError> {
    let n = clamp(max_results, 1, DRIVE_MAX_FILES);
    let mut q = format!(
        "trashed = false and (name contains '{}' or fullText contains '{}')",
        escape_drive_query_value(query),
        escape_drive_query_value(query)
    );
    if let Some(m) = mime_type.filter(|s| !s.trim().is_empty()) {
        q.push_str(&format!(
            " and mimeType = '{}'",
            escape_drive_query_value(m)
        ));
    }

    let resp = google_request(
        io,
        template,
        reqwest::Method::GET,
        DRIVE_BASE,
        &[
            ("q", q),
            ("pageSize", n.to_string()),
            ("orderBy", "modifiedTime desc".to_string()),
            (
                "fields",
                "nextPageToken,files(id,name,mimeType,modifiedTime,size,webViewLink)".to_string(),
            ),
            // Shared-drive items are invisible without both flags.
            ("includeItemsFromAllDrives", "true".to_string()),
            ("supportsAllDrives", "true".to_string()),
        ],
        None,
    )
    .await?;

    let files: Vec<DriveFileMeta> = resp
        .get("files")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|f| DriveFileMeta {
                    id: str_field(f, "id"),
                    name: str_field(f, "name"),
                    mime_type: str_field(f, "mimeType"),
                    modified_time: str_field(f, "modifiedTime"),
                    size: str_field(f, "size"),
                    web_view_link: str_field(f, "webViewLink"),
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(DriveSearchResult {
        count: files.len(),
        truncated: resp.get("nextPageToken").and_then(|v| v.as_str()).is_some(),
        files,
    })
}

pub(super) async fn drive_read<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    file_id: &str,
) -> Result<DriveReadResult, GoogleApiError> {
    let id = extract_drive_file_id(file_id);
    // Metadata first: the MIME type decides export vs download.
    let meta = google_request(
        io,
        template,
        reqwest::Method::GET,
        &format!("{DRIVE_BASE}/{}", encode_path_component(&id)),
        &[
            ("fields", "id,name,mimeType,size".to_string()),
            ("supportsAllDrives", "true".to_string()),
        ],
        None,
    )
    .await?;
    let name = str_field(&meta, "name");
    let mime = str_field(&meta, "mimeType");
    io.reject_derived(&mime)?;

    // Binary content must never pass through lossy UTF-8 or an in-process parser.
    if let Some(format) = drive_document::format(&mime) {
        use drive_document::{message, Notice};
        use crate::trigger_route::texts::Lang;
        let mut result = DriveReadResult {
            id, name, mime_type: mime, exported_as: None, content: String::new(),
            truncated: false, note: None,
        };
        let refusal = if !drive_document::size_allowed(&meta) {
            Some(Notice::Oversize)
        } else if !io.supports_drive_documents() {
            Some(Notice::Legacy)
        } else { None };
        if let Some(notice) = refusal {
            result.note = Some(message(notice, Lang::En).into());
            return Ok(result);
        }
        io.checkpoint()?;
        if let Ok(context) = template.confirmation() { context.current().map_err(confirmation_error)?; }
        let bytes = io.bytes(NativeStep {
            template, method: reqwest::Method::GET,
            url: format!("{DRIVE_BASE}/{}", encode_path_component(&result.id)),
            query: vec![("alt".into(), "media".into()), ("supportsAllDrives".into(), "true".into())],
            body: None, if_match: None,
        }).await;
        io.checkpoint()?;
        let bytes = match bytes {
            Ok(bytes) if bytes.len() <= drive_document::MAX_BYTES => bytes,
            Ok(_) => {
                result.note = Some(message(Notice::Oversize, Lang::En).into());
                return Ok(result);
            },
            Err(error) => return Err(error),
        };
        let parsed = io.extract_document(bytes, format).await;
        io.checkpoint()?;
        match parsed {
            Ok(raw) => {
                // Scan the full extraction, including text beyond the displayed prefix.
                // Credential owners still scrub the final tool result; normal tool-result
                // redaction remains in the existing model-bound pipeline.
                io.reject_derived(&raw)?;
                if !write_response_safe(&json!({"name":result.name, "content":raw})) {
                    return Err(GoogleApiError::Forbidden(message(Notice::Screened, Lang::En).into()));
                }
                let raw = io.sanitize(&duduclaw_security::one_time_credential::strip_one_time_credentials(&raw).text);
                (result.content, result.truncated) = truncate_text(&raw, drive_document::MAX_CHARS);
                let notice = if result.content.trim().is_empty() { Notice::Empty }
                    else if result.truncated { Notice::Truncated } else { Notice::Untrusted };
                result.note = Some(message(notice, Lang::En).into());
            },
            Err(_) => result.note = Some(message(Notice::Unavailable, Lang::En).into()),
        }
        return Ok(result);
    }

    // Google-native exports and text downloads keep their existing behavior.
    let (url, query, exported_as) = match export_mime_for(&mime) {
        Some(export_mime) => (
            format!("{DRIVE_BASE}/{}/export", encode_path_component(&id)),
            vec![("mimeType", export_mime.to_string())],
            Some(export_mime.to_string()),
        ),
        None if is_text_like_mime(&mime) => (
            format!("{DRIVE_BASE}/{}", encode_path_component(&id)),
            vec![("alt", "media".to_string()), ("supportsAllDrives", "true".to_string())],
            None,
        ),
        None => {
            let notice = if mime.split('/').next() == Some("image") {
                drive_document::Notice::Image
            } else { drive_document::Notice::Unavailable };
            return Ok(DriveReadResult {
                id, name, mime_type: mime, exported_as: None, content: String::new(), truncated: false,
                note: Some(drive_document::message(notice, crate::trigger_route::texts::Lang::En).into()),
            });
        }
    };

    let raw = google_request_text(io, template, reqwest::Method::GET, &url, &query).await?;
    let raw = io.sanitize(&raw);
    let (content, truncated) = truncate_text(&raw, DOC_TEXT_MAX_CHARS);
    let note = (exported_as.as_deref() == Some("text/csv"))
        .then(|| "Sheets export covers the FIRST sheet only — use sheets_read for a specific range or tab.".to_string());

    Ok(DriveReadResult {
        id,
        name,
        mime_type: mime,
        exported_as,
        content,
        truncated,
        note,
    })
}

pub(super) async fn docs_read<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    document_id: &str,
) -> Result<DocsReadResult, GoogleApiError> {
    let id = extract_drive_file_id(document_id);
    let resp = google_request(
        io,
        template,
        reqwest::Method::GET,
        &format!("{DOCS_BASE}/{}", encode_path_component(&id)),
        &[],
        None,
    )
    .await?;

    let mut text = String::new();
    collect_doc_text(
        resp.get("body")
            .and_then(|b| b.get("content"))
            .unwrap_or(&Value::Null),
        &mut text,
    );
    let text = io.sanitize(&text);
    let (text, truncated) = truncate_text(&text, DOC_TEXT_MAX_CHARS);

    Ok(DocsReadResult {
        document_id: str_field(&resp, "documentId"),
        title: str_field(&resp, "title"),
        text,
        truncated,
    })
}

pub(super) async fn docs_append<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    document_id: &str,
    text: &str,
) -> Result<DocsAppendResult, GoogleApiError> {
    let id = extract_drive_file_id(document_id);
    let body = json!({
        "requests": [{
            "insertText": {
                "text": text,
                // Empty EndOfSegmentLocation = end of the document body.
                "endOfSegmentLocation": {}
            }
        }]
    });
    google_request(
        io,
        template,
        reqwest::Method::POST,
        &format!("{DOCS_BASE}/{}:batchUpdate", encode_path_component(&id)),
        &[],
        Some(&body),
    )
    .await?;

    Ok(DocsAppendResult {
        document_id: id,
        appended_chars: text.chars().count(),
    })
}

fn response_id<I: LocalIo>(io: &mut I, response: &Value, field: &str) -> Result<String, GoogleApiError> {
    let id = response.get(field).and_then(Value::as_str).filter(|id| crate::google_workspace::native_call::safe_gmail_component(id))
        .ok_or_else(|| GoogleApiError::Api { status: 502, message: format!("Google returned no valid {field}; check the resource before retrying.") })?;
    io.reject_derived(id)?;
    Ok(id.to_owned())
}

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/google_workspace/native_confirmed_program.inc.rs"));

async fn native_write<I: LocalIo>(io: &mut I, template: &NativeCallTemplate) -> Result<Value, GoogleApiError> {
    use ParsedNativeArguments::*;
    match template.parsed() {
        DocsCreate { title, body } => {
            let response = google_request(io, template, reqwest::Method::POST, DOCS_BASE, &[], Some(&json!({"title":title}))).await?;
            let id = response_id(io, &response, "documentId")?;
            if let Some(text) = body {
                if docs_append(io, template, &id, text).await.is_err() {
                    return Err(GoogleApiError::Api { status: 502, message: format!(
                        "Google Doc {id} was created, but initial text insertion was not confirmed. Check https://docs.google.com/document/d/{id}/edit before retrying."
                    ) });
                }
            }
            Ok(json!({"documentId":id,"title":title,"url":format!("https://docs.google.com/document/d/{id}/edit")}))
        }
        DocsReplace { document, find, replace, match_case } => {
            let id = extract_drive_file_id(document);
            let response = google_request(io, template, reqwest::Method::POST,
                &format!("{DOCS_BASE}/{}:batchUpdate", encode_path_component(&id)), &[],
                Some(&json!({"requests":[{"replaceAllText":{"containsText":{"text":find,"matchCase":match_case},"replaceText":replace}}]}))).await?;
            // Missing replies are not evidence that zero occurrences changed.
            let changed = response.pointer("/replies/0/replaceAllText/occurrencesChanged").and_then(Value::as_u64)
                .or_else(|| response.pointer("/replies/0/replaceAllText").filter(|v| v.is_object()).map(|_| 0))
                .ok_or_else(|| GoogleApiError::Api { status: 502, message: "Google returned no replaceAllText result; check the document before retrying.".into() })?;
            Ok(json!({"documentId":id,"url":format!("https://docs.google.com/document/d/{id}/edit"),"occurrencesChanged":changed}))
        }
        SheetsCreate { title, sheet_names } => {
            let mut body = json!({"properties":{"title":title}});
            if let Some(names) = sheet_names {
                if !names.is_empty() { body["sheets"] = json!(names.iter().map(|name| json!({"properties":{"title":name}})).collect::<Vec<_>>()); }
            }
            let response = google_request(io, template, reqwest::Method::POST, SHEETS_BASE, &[], Some(&body)).await?;
            let id = response_id(io, &response, "spreadsheetId")?;
            Ok(json!({"spreadsheetId":id,"title":title,"url":format!("https://docs.google.com/spreadsheets/d/{id}/edit")}))
        }
        SheetsUpdate { spreadsheet, range, values, input_option } => {
            let id = extract_spreadsheet_id(spreadsheet);
            let response = google_request(io, template, reqwest::Method::PUT,
                &format!("{SHEETS_BASE}/{}/values/{}", encode_path_component(&id), encode_path_component(range)),
                &[("valueInputOption", input_option.clone())], Some(&json!({"range":range,"majorDimension":"ROWS","values":values}))).await?;
            Ok(json!({"spreadsheetId":id,"url":format!("https://docs.google.com/spreadsheets/d/{id}/edit"),
                "updatedRange":io.sanitize(&duduclaw_core::truncate_chars(response.get("updatedRange").and_then(Value::as_str).unwrap_or(range),1000)),
                "updatedCells":response.get("updatedCells").and_then(Value::as_u64)}))
        }
        CalendarUpdate { calendar, event, patch, notify } => {
            // Always a Send effect: sendUpdates controls notifications, not
            // whether an attendee's calendar can change.
            let response = google_request(io, template, reqwest::Method::PATCH,
                &format!("{CALENDAR_BASE}/calendars/{}/events/{}", encode_path_component(calendar), encode_path_component(event)),
                &[("sendUpdates", if *notify { "all" } else { "none" }.into())], Some(patch)).await?;
            let id = response_id(io, &response, "id")?;
            Ok(json!({"id":id,"htmlLink":io.sanitize(&duduclaw_core::truncate_chars(response.get("htmlLink").and_then(Value::as_str).unwrap_or(""),2000)),
                "sendUpdates":if *notify { "all" } else { "none" }}))
        }
        _ => Err(io.refuse()),
    }
}

pub(super) async fn slides_read<I: LocalIo>(
    io: &mut I,
    template: &NativeCallTemplate,
    presentation_id: &str,
) -> Result<SlidesReadResult, GoogleApiError> {
    let id = extract_drive_file_id(presentation_id);
    let resp = google_request(
        io,
        template,
        reqwest::Method::GET,
        &format!("{SLIDES_BASE}/{}", encode_path_component(&id)),
        &[],
        None,
    )
    .await?;

    let slides: Vec<SlideText> = resp
        .get("slides")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, s)| {
                    let mut text = String::new();
                    collect_slide_text(s.get("pageElements").unwrap_or(&Value::Null), &mut text);
                    SlideText {
                        index: i + 1,
                        object_id: str_field(s, "objectId"),
                        text: truncate_text(&io.sanitize(&text), DOC_TEXT_MAX_CHARS).0,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(SlidesReadResult {
        presentation_id: str_field(&resp, "presentationId"),
        title: str_field(&resp, "title"),
        slide_count: slides.len(),
        slides,
    })
}

pub(super) fn clamp(n: u32, lo: u32, hi: u32) -> u32 {
    n.max(lo).min(hi)
}

pub(super) fn truncate_text(s: &str, max_chars: usize) -> (String, bool) {
    if s.chars().count() <= max_chars {
        return (s.to_string(), false);
    }
    (s.chars().take(max_chars).collect(), true)
}

pub(super) fn escape_drive_query_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            // Control characters have no place in a query literal.
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

pub(super) fn export_mime_for(mime: &str) -> Option<&'static str> {
    match mime {
        "application/vnd.google-apps.document" => Some("text/plain"),
        "application/vnd.google-apps.spreadsheet" => Some("text/csv"),
        "application/vnd.google-apps.presentation" => Some("text/plain"),
        _ => None,
    }
}

pub(super) fn is_text_like_mime(mime: &str) -> bool {
    let base = mime.split(';').next().unwrap_or(mime).trim();
    base.starts_with("text/")
        || matches!(
            base,
            "application/json"
                | "application/xml"
                | "application/x-yaml"
                | "application/yaml"
                | "application/x-ndjson"
                | "application/toml"
        )
}

pub(super) fn extract_drive_file_id(input: &str) -> String {
    let s = input.trim();
    if let Some(after) = s.split("/d/").nth(1) {
        let after = after.strip_prefix("e/").unwrap_or(after);
        let id: String = after
            .chars()
            .take_while(|c| *c != '/' && *c != '#' && *c != '?')
            .collect();
        if !id.is_empty() {
            return id;
        }
    }
    // Legacy `open?id=<ID>` / `uc?id=<ID>` links.
    if let Some(after) = s.split("id=").nth(1) {
        let id: String = after
            .chars()
            .take_while(|c| *c != '&' && *c != '#')
            .collect();
        if !id.is_empty() {
            return id;
        }
    }
    s.to_string()
}

pub(super) fn collect_doc_text(content: &Value, out: &mut String) {
    let Some(arr) = content.as_array() else {
        return;
    };
    for el in arr {
        if let Some(paragraph) = el.get("paragraph") {
            if let Some(elements) = paragraph.get("elements").and_then(|v| v.as_array()) {
                for e in elements {
                    if let Some(t) = e
                        .get("textRun")
                        .and_then(|t| t.get("content"))
                        .and_then(|v| v.as_str())
                    {
                        out.push_str(t);
                    }
                }
            }
        } else if let Some(table) = el.get("table") {
            for row in table
                .get("tableRows")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                for cell in row
                    .get("tableCells")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    collect_doc_text(cell.get("content").unwrap_or(&Value::Null), out);
                }
            }
        }
        // sectionBreak / tableOfContents carry no author text of their own.
    }
}

pub(super) fn collect_slide_text(page_elements: &Value, out: &mut String) {
    let Some(arr) = page_elements.as_array() else {
        return;
    };
    for el in arr {
        if let Some(text) = el.get("shape").and_then(|s| s.get("text")) {
            append_slide_text_elements(text, out);
        }
        if let Some(table) = el.get("table") {
            for row in table
                .get("tableRows")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                for cell in row
                    .get("tableCells")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    if let Some(text) = cell.get("text") {
                        append_slide_text_elements(text, out);
                    }
                }
            }
        }
        if let Some(children) = el.get("elementGroup").and_then(|g| g.get("children")) {
            collect_slide_text(children, out);
        }
    }
}

pub(super) fn append_slide_text_elements(text: &Value, out: &mut String) {
    let Some(elements) = text.get("textElements").and_then(|v| v.as_array()) else {
        return;
    };
    for e in elements {
        if let Some(t) = e
            .get("textRun")
            .and_then(|r| r.get("content"))
            .and_then(|v| v.as_str())
        {
            out.push_str(t);
        }
    }
}

pub(super) fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

pub(super) fn extract_form_id(input: &str) -> String {
    let s = input.trim();
    if let Some(after) = s.split("/d/").nth(1) {
        // The viewer form embeds the published id under an extra `e/` segment.
        let after = after.strip_prefix("e/").unwrap_or(after);
        let id: String = after
            .chars()
            .take_while(|c| *c != '/' && *c != '#' && *c != '?')
            .collect();
        if !id.is_empty() {
            return id;
        }
    }
    s.to_string()
}

pub(super) fn parse_form_item(item: &Value) -> Option<FormQuestion> {
    let question = item.get("questionItem")?.get("question")?;
    let (kind, options) = if let Some(choice) = question.get("choiceQuestion") {
        let opts = choice
            .get("options")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .map(|o| {
                        // An "Other" option has no `value`, only `isOther`.
                        o.get("value")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| "(other)".to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        ("choice", opts)
    } else if question.get("textQuestion").is_some() {
        ("text", Vec::new())
    } else if question.get("scaleQuestion").is_some() {
        ("scale", Vec::new())
    } else if question.get("dateQuestion").is_some() {
        ("date", Vec::new())
    } else if question.get("timeQuestion").is_some() {
        ("time", Vec::new())
    } else if question.get("fileUploadQuestion").is_some() {
        ("file_upload", Vec::new())
    } else if question.get("ratingQuestion").is_some() {
        ("rating", Vec::new())
    } else if question.get("rowQuestion").is_some() {
        ("row", Vec::new())
    } else {
        ("other", Vec::new())
    };

    Some(FormQuestion {
        question_id: str_field(question, "questionId"),
        title: str_field(item, "title"),
        kind: kind.to_string(),
        options,
        required: question
            .get("required")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

pub(super) fn parse_form_response(resp: &Value) -> FormResponseEntry {
    let mut answers = std::collections::BTreeMap::new();
    if let Some(map) = resp.get("answers").and_then(|v| v.as_object()) {
        for (qid, ans) in map {
            let joined = ans
                .get("textAnswers")
                .and_then(|t| t.get("answers"))
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.get("value").and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            answers.insert(qid.clone(), joined);
        }
    }
    FormResponseEntry {
        response_id: str_field(resp, "responseId"),
        // `lastSubmittedTime` is the edit-aware timestamp; fall back to create.
        submitted_at: {
            let last = str_field(resp, "lastSubmittedTime");
            if last.is_empty() {
                str_field(resp, "createTime")
            } else {
                last
            }
        },
        respondent_email: str_field(resp, "respondentEmail"),
        answers,
    }
}

pub(super) fn parse_task(t: &Value) -> TaskEntry {
    TaskEntry {
        id: str_field(t, "id"),
        title: str_field(t, "title"),
        notes: str_field(t, "notes"),
        status: str_field(t, "status"),
        due: str_field(t, "due"),
        completed: str_field(t, "completed"),
        parent: str_field(t, "parent"),
    }
}

pub(super) fn extract_spreadsheet_id(input: &str) -> String {
    let s = input.trim();
    if let Some(after) = s.split("/d/").nth(1) {
        // Take up to the next path separator or fragment/query.
        let id: String = after
            .chars()
            .take_while(|c| *c != '/' && *c != '#' && *c != '?')
            .collect();
        if !id.is_empty() {
            return id;
        }
    }
    s.to_string()
}

pub(super) fn encode_path_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{:02X}", b));
            }
        }
    }
    out
}

pub(super) fn cell_to_string(cell: &Value) -> String {
    match cell {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub(super) fn encode_header_word(s: &str) -> String {
    if s.is_ascii() && !s.chars().any(|c| c.is_control()) {
        s.to_string()
    } else {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(s.as_bytes());
        format!("=?UTF-8?B?{b64}?=")
    }
}

pub(super) fn build_rfc2822(to: &str, subject: &str, body: &str, cc: Option<&str>) -> String {
    let mut msg = String::new();
    msg.push_str(&format!("To: {to}\r\n"));
    if let Some(cc) = cc {
        if !cc.is_empty() {
            msg.push_str(&format!("Cc: {cc}\r\n"));
        }
    }
    msg.push_str(&format!("Subject: {}\r\n", encode_header_word(subject)));
    msg.push_str("MIME-Version: 1.0\r\n");
    msg.push_str("Content-Type: text/plain; charset=\"UTF-8\"\r\n");
    msg.push_str("Content-Transfer-Encoding: 8bit\r\n");
    msg.push_str("\r\n");
    msg.push_str(body);
    msg
}

pub(super) fn encode_raw_message(raw: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.as_bytes())
}

pub(super) fn decode_b64url(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE
        .decode(s)
        .ok()
        .or_else(|| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(s)
                .ok()
        })
}

pub(super) fn header_value(headers: &Value, name: &str) -> Option<String> {
    headers.as_array()?.iter().find_map(|h| {
        let hn = h.get("name").and_then(|n| n.as_str())?;
        if hn.eq_ignore_ascii_case(name) {
            h.get("value")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        } else {
            None
        }
    })
}

pub(super) fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

pub(super) fn extract_message_body(payload: &Value) -> String {
    if let Some(t) = find_part_text(payload, "text/plain") {
        return t;
    }
    if let Some(h) = find_part_text(payload, "text/html") {
        return html_to_text(&h);
    }
    String::new()
}

pub(super) fn find_part_text(node: &Value, want_mime: &str) -> Option<String> {
    let mime = node.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
    if mime == want_mime {
        if let Some(data) = node
            .get("body")
            .and_then(|b| b.get("data"))
            .and_then(|d| d.as_str())
        {
            if let Some(bytes) = decode_b64url(data) {
                return Some(String::from_utf8_lossy(&bytes).to_string());
            }
        }
    }
    if let Some(parts) = node.get("parts").and_then(|p| p.as_array()) {
        for p in parts {
            if let Some(t) = find_part_text(p, want_mime) {
                return Some(t);
            }
        }
    }
    None
}

pub(super) fn collect_attachments(payload: &Value) -> Vec<GmailAttachment> {
    let mut out = Vec::new();
    collect_attachments_rec(payload, &mut out);
    out
}

pub(super) fn collect_attachments_rec(node: &Value, out: &mut Vec<GmailAttachment>) {
    let filename = node.get("filename").and_then(|v| v.as_str()).unwrap_or("");
    if crate::approval::standing_send::mime::part_is_attachment(node) {
        let size = node
            .get("body")
            .and_then(|b| b.get("size"))
            .and_then(|s| s.as_u64())
            .unwrap_or(0);
        out.push(GmailAttachment {
            filename: duduclaw_security::one_time_credential::strip_one_time_credentials(filename).text,
            size,
        });
    }
    if let Some(parts) = node.get("parts").and_then(|p| p.as_array()) {
        for p in parts {
            collect_attachments_rec(p, out);
        }
    }
}

pub(super) fn event_time(node: &Value, key: &str) -> String {
    node.get(key)
        .and_then(|s| s.get("dateTime").or_else(|| s.get("date")))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

pub(super) fn extract_meet_link(event: &Value) -> Option<String> {
    if let Some(link) = event.get("hangoutLink").and_then(|v| v.as_str()) {
        if !link.is_empty() {
            return Some(link.to_string());
        }
    }
    event
        .get("conferenceData")
        .and_then(|c| c.get("entryPoints"))
        .and_then(|e| e.as_array())
        .and_then(|eps| {
            eps.iter().find_map(|ep| {
                let kind = ep
                    .get("entryPointType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if kind == "video" {
                    ep.get("uri")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                } else {
                    None
                }
            })
        })
}

pub(super) fn parse_calendar_event(item: &Value) -> CalendarEvent {
    CalendarEvent {
        id: item
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        summary: item
            .get("summary")
            .and_then(|v| v.as_str())
            .unwrap_or("(no title)")
            .to_string(),
        start: event_time(item, "start"),
        end: event_time(item, "end"),
        location: item
            .get("location")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        html_link: item
            .get("htmlLink")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        meet_link: extract_meet_link(item),
        attendees_count: item
            .get("attendees")
            .and_then(|a| a.as_array())
            .map(|a| a.len())
            .unwrap_or(0),
    }
}

pub(super) fn extract_api_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| body.to_string())
}

pub(super) fn scope_guidance(api_error_body: &str) -> String {
    let (reason, enable_url) = crate::google_workspace::permission_failure(api_error_body);
    match reason.as_str() {
        "SERVICE_DISABLED" | "accessNotConfigured" => match enable_url {
            Some(url) => format!("Google API is disabled ({reason}). Enable this API: {url}"),
            None => format!("Google API is disabled ({reason}). Enable it in Google Cloud Console > APIs & services > Library."),
        },
        "ACCESS_TOKEN_SCOPE_INSUFFICIENT" | "insufficientPermissions" | "insufficient_scope" => format!(
            "Google denied the request (403): insufficient authentication scopes. Reconnect Google from the dashboard Integrations → Google page to grant: {}.",
            REQUIRED_SCOPES.join(", ")
        ),
        _ => format!("Google denied the request (403): {reason}."),
    }
}

pub(super) enum Outcome {
    Chat(Value),
    Write { data: Value, created_id_field: Option<&'static str> },
    GmailSearch(GmailSearchResult),
    GmailRead(GmailReadResult),
    GmailDraft(GmailDraftResult),
    CalendarList(CalendarEventsResult),
    CalendarCreate(CalendarCreateResult),
    SheetsRead(SheetsReadResult),
    SheetsAppend(SheetsAppendResult),
    FormsGet(FormResult),
    FormsResponses(FormResponsesResult),
    TasksLists(TaskListsResult),
    TasksList(TasksResult),
    TasksCreate(TaskEntry),
    TasksComplete(TaskEntry),
    DriveSearch(DriveSearchResult),
    DriveRead(DriveReadResult),
    DocsRead(DocsReadResult),
    DocsAppend(DocsAppendResult),
    SlidesRead(SlidesReadResult),
}

fn tool_text(text: &str) -> Value {
    json!({"content":[{"type":"text","text":text}]})
}
fn tool_error(text: &str) -> Value {
    json!({"content":[{"type":"text","text":text}],"isError":true})
}
/// Only what Google reported: attendees are mentioned only when the event
/// has some (and "added", not "notified" — whether Google emailed them is
/// not reported), an empty link is left out.
pub(super) fn calendar_created_text(r: &CalendarCreateResult) -> String {
    let mut text = format!(
        "Calendar event created (externally visible).\nEvent ID: {}\nSummary: {}\nStart: {}\nEnd: {}",
        r.id, r.summary, r.start, r.end
    );
    if !r.html_link.is_empty() {
        text.push_str(&format!("\nLink: {}", r.html_link));
    }
    if r.attendees_invited > 0 {
        text.push_str(&format!("\nAttendees added: {}", r.attendees_invited));
    } else {
        text.push_str("\nAttendees: none");
    }
    if let Some(meet) = r.meet_link.as_deref() {
        text.push_str(&format!("\nGoogle Meet: {meet}"));
    }
    text
}

/// Counts appear only when the service reported them.
pub(super) fn sheets_appended_text(r: &SheetsAppendResult) -> String {
    let mut text = match r.updated_rows {
        Some(1) => "Appended 1 row to the sheet.".to_string(),
        Some(n) => format!("Appended {n} rows to the sheet."),
        None => "Appended a row to the sheet.".to_string(),
    };
    if !r.updated_range.is_empty() {
        text.push_str(&format!("\nUpdated range: {}", r.updated_range));
    }
    if let Some(n) = r.updated_rows {
        text.push_str(&format!("\nUpdated rows: {n}"));
    }
    if let Some(n) = r.updated_cells {
        text.push_str(&format!("\nUpdated cells: {n}"));
    }
    if let Some(note) = r.note.as_deref() {
        text.push_str(&format!("\nNote: {note}"));
    }
    text
}

// Use the shared input guard on every echoed field and on the assembled output,
// just as untrusted Google read content is screened before returning to the model.
fn write_response_safe(value: &Value) -> bool {
    fn fields<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
        match value {
            Value::String(s) => out.push(s),
            Value::Array(a) => a.iter().for_each(|v| fields(v, out)),
            Value::Object(o) => o.values().for_each(|v| fields(v, out)),
            _ => {},
        }
    }
    let mut strings = Vec::new();
    fields(value, &mut strings);
    let safe = |text: &str| {
        let scan = duduclaw_security::input_guard::scan_input(text, duduclaw_security::input_guard::DEFAULT_BLOCK_THRESHOLD);
        !scan.blocked && scan.matched_rules.is_empty()
    };
    strings.iter().all(|s| safe(s)) && safe(&strings.join(" ")) && safe(&strings.join("")) && safe(&value.to_string())
}

pub(super) fn render<I: LocalRender>(value: Outcome, io: &mut I) -> Value {
    match value {
        Outcome::Chat(r) => render_chat(&r, io),
        Outcome::Write { data: r, created_id_field } => {
            if !write_response_safe(&r) { return tool_error("Google response failed content screening; check the resource before retrying."); }
            let mut result = render_json(&r, io);
            if result.get("isError").and_then(Value::as_bool) != Some(true) {
                if let Some(field) = created_id_field {
                    result["_meta"]["duduclaw_created_ref"] = json!({"id":r[field],"label":r["title"]});
                }
                if r["status"] == "sent" && r["id"].is_string() {
                    result["_meta"]["duduclaw_sent_message_id"] = r["id"].clone();
                }
                result["structuredContent"] = r;
            }
            result
        },
        Outcome::GmailSearch(r) => render_json(&r, io),
        Outcome::GmailRead(r) => render_json(&r, io),
        Outcome::CalendarList(r) => render_json(&r, io),
        Outcome::SheetsRead(r) => render_json(&r, io),
        Outcome::FormsGet(r) => render_json(&r, io),
        Outcome::FormsResponses(r) => render_json(&r, io),
        Outcome::TasksLists(r) => render_json(&r, io),
        Outcome::TasksList(r) => render_json(&r, io),
        Outcome::DriveSearch(r) => render_json(&r, io),
        Outcome::DriveRead(r) => {
            if !write_response_safe(&json!(&r)) {
                return tool_error(drive_document::message(drive_document::Notice::Screened, crate::trigger_route::texts::Lang::En));
            }
            render_json(&r, io)
        },
        Outcome::DocsRead(r) => render_json(&r, io),
        Outcome::SlidesRead(r) => render_json(&r, io),
        // Last line of defence for every backend: no id, no "created".
        Outcome::GmailDraft(r) if r.draft_id.trim().is_empty() => tool_error(
            "Gmail returned no draft id; the draft may not have been created. Check Gmail drafts before retrying.",
        ),
        Outcome::CalendarCreate(r) if r.id.trim().is_empty() => tool_error(
            "Google Calendar returned no event id; the event may not have been created. Check the calendar before retrying.",
        ),
        Outcome::GmailDraft(r) => {
            let projected = json!({"draft_id":r.draft_id,"message_id":r.message_id,"to":r.to,"subject":r.subject});
            if !write_response_safe(&projected) { return tool_error("Google response failed content screening; check Gmail drafts before retrying."); }
            if let Err(error) = io.inspect_curated(&projected) { return tool_error(&error.to_string()); }
            let mut result = tool_text(&format!(
                "Draft created — NOT sent. Review and send it manually in Gmail.\nDraft ID: {}\nTo: {}\nSubject: {}",
                r.draft_id, r.to, r.subject
            ));
            result["_meta"]["duduclaw_pending_draft_id"] = serde_json::json!(r.draft_id);
            result["_meta"]["duduclaw_created_ref"] = json!({"id": r.draft_id, "label": r.subject});
            result["structuredContent"] = json!({"draft_id":r.draft_id,"message_id":r.message_id,"url":"https://mail.google.com/mail/u/0/#drafts"});
            result
        },
        Outcome::CalendarCreate(r) => {
            let mut result = tool_text(&calendar_created_text(&r));
            result["_meta"]["duduclaw_created_ref"] = json!({"id": r.id, "label": r.summary});
            result
        },
        Outcome::SheetsAppend(r) => tool_text(&sheets_appended_text(&r)),
        Outcome::TasksCreate(t) => {
            let mut result = tool_text(&format!(
                "Task created in the user's Google Tasks.\nTask ID: {}\nTitle: {}\nStatus: {}\nDue: {}",
                t.id,
                t.title,
                t.status,
                if t.due.is_empty() { "(none)" } else { &t.due }
            ));
            result["_meta"]["duduclaw_created_ref"] = json!({"id": t.id, "label": t.title});
            result
        },
        Outcome::TasksComplete(t) => tool_text(&format!(
            "Task marked completed.\nTask ID: {}\nTitle: {}\nStatus: {}",
            t.id, t.title, t.status
        )),
        Outcome::DocsAppend(r) => tool_text(&format!(
            "Appended to the Google Doc.\nDocument ID: {}\nCharacters appended: {}",
            r.document_id, r.appended_chars
        )),
    }
}
pub(super) async fn run<I: LocalIo>(template: &NativeCallTemplate, io: &mut I) -> Value {
    if let Err(e) = io.checkpoint() {
        return tool_error(&e.to_string());
    }
    let result: Result<Outcome, GoogleApiError> = match template.parsed() {
        ParsedNativeArguments::GmailSend { .. } | ParsedNativeArguments::CalendarDelete { .. } => {
            confirmed_effect(io, template).await.map(|data| Outcome::Write { data, created_id_field: None })
        }
        ParsedNativeArguments::DocsCreate { .. } | ParsedNativeArguments::DocsReplace { .. }
        | ParsedNativeArguments::SheetsCreate { .. } | ParsedNativeArguments::SheetsUpdate { .. }
        | ParsedNativeArguments::CalendarUpdate { .. } => native_write(io, template).await.map(|data| Outcome::Write {
            data,
            created_id_field: match template.parsed() {
                ParsedNativeArguments::DocsCreate { .. } => Some("documentId"),
                ParsedNativeArguments::SheetsCreate { .. } => Some("spreadsheetId"),
                _ => None,
            },
        }),
        ParsedNativeArguments::ChatSend(args) => async {
            let endpoint = chat_read::messages_endpoint(&args.space)
                .map_err(|message| GoogleApiError::Api { status:400, message })?;
            let mut query = vec![("requestId", template.meet_request_id().to_owned())];
            if args.thread.is_some() { query.push(("messageReplyOption", "REPLY_MESSAGE_OR_FAIL".into())); }
            let response = google_request(io, template, reqwest::Method::POST, &endpoint, &query, Some(&args.body())).await?;
            let name = response["name"].as_str().filter(|name|
                name.strip_prefix(&format!("{}/messages/", args.space)).is_some_and(|id|
                    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))))
                .ok_or_else(|| GoogleApiError::Api { status:502, message:"result_unconfirmed".into() })?;
            Ok(Outcome::Write {
                data: json!({"status":"sent", "name":name, "request_id":template.meet_request_id()}),
                created_id_field: None,
            })
        }.await,
        ParsedNativeArguments::ChatSpaces(args) => chat_spaces(io, template, args).await.map(Outcome::Chat),
        ParsedNativeArguments::ChatMessages(args) => chat_messages(io, template, args).await.map(Outcome::Chat),
        ParsedNativeArguments::GmailSearch { query, max } => {
            gmail_search(io, template, query, *max)
                .await
                .map(Outcome::GmailSearch)
        }
        ParsedNativeArguments::GmailRead { message_id } => gmail_read(io, template, message_id)
            .await
            .map(Outcome::GmailRead),
        ParsedNativeArguments::GmailDraft {
            to,
            subject,
            body,
            cc, thread_id, in_reply_to, references,
        } => gmail_draft_with_reply(io, template, to, subject, body, cc.as_deref(), thread_id.as_deref(), in_reply_to.as_deref(), references.as_deref())
            .await
            .map(Outcome::GmailDraft),
        ParsedNativeArguments::CalendarList { min, max_time, max } => {
            calendar_list_events(io, template, min.as_deref(), max_time.as_deref(), *max)
                .await
                .map(Outcome::CalendarList)
        }
        ParsedNativeArguments::CalendarCreate {
            summary,
            start,
            end,
            description,
            attendees,
            with_meet,
        } => calendar_create_event(
            io,
            template,
            summary,
            start,
            end,
            description.as_deref(),
            attendees.as_deref(),
            *with_meet,
        )
        .await
        .map(Outcome::CalendarCreate),
        ParsedNativeArguments::SheetsRead { spreadsheet, range } => {
            sheets_read(io, template, spreadsheet, range)
                .await
                .map(Outcome::SheetsRead)
        }
        ParsedNativeArguments::SheetsAppend {
            spreadsheet,
            range,
            values,
        } => sheets_append(io, template, spreadsheet, range, values.clone())
            .await
            .map(Outcome::SheetsAppend),
        ParsedNativeArguments::FormsGet { form } => {
            forms_get(io, template, form).await.map(Outcome::FormsGet)
        }
        ParsedNativeArguments::FormsResponses { form } => forms_list_responses(io, template, form)
            .await
            .map(Outcome::FormsResponses),
        ParsedNativeArguments::TasksLists => tasks_list_tasklists(io, template)
            .await
            .map(Outcome::TasksLists),
        ParsedNativeArguments::TasksList {
            list_id,
            show_completed,
            max,
        } => tasks_list(io, template, list_id, *show_completed, *max)
            .await
            .map(Outcome::TasksList),
        ParsedNativeArguments::TasksCreate {
            list_id,
            title,
            notes,
            due,
        } => tasks_create(
            io,
            template,
            list_id,
            title,
            notes.as_deref(),
            due.as_deref(),
        )
        .await
        .map(Outcome::TasksCreate),
        ParsedNativeArguments::TasksComplete { list_id, task_id } => {
            tasks_complete(io, template, list_id, task_id)
                .await
                .map(Outcome::TasksComplete)
        }
        ParsedNativeArguments::DriveSearch { query, mime, max } => {
            drive_search(io, template, query, mime.as_deref(), *max)
                .await
                .map(Outcome::DriveSearch)
        }
        ParsedNativeArguments::DriveRead { file } => {
            drive_read(io, template, file).await.map(Outcome::DriveRead)
        }
        ParsedNativeArguments::DocsRead { document } => docs_read(io, template, document)
            .await
            .map(Outcome::DocsRead),
        ParsedNativeArguments::DocsAppend { document, text } => {
            docs_append(io, template, document, text)
                .await
                .map(Outcome::DocsAppend)
        }
        ParsedNativeArguments::SlidesRead { presentation } => {
            slides_read(io, template, presentation)
                .await
                .map(Outcome::SlidesRead)
        }
    };
    if let Err(e) = io.checkpoint() {
        return tool_error(&e.to_string());
    }
    match result {
        Ok(value) => render(value, io),
        Err(e) => {
            let mut value = tool_error(&e.to_string());
            // RM-130: a tool failure always carries a reason.
            duduclaw_core::tool_error_reason::ensure_error_reason(template.tool(), None, &mut value);
            value
        }
    }
}
// Every representation transform stays in this owner-local instance.
pub(super) fn contains_representation(value: &str, secret: &str) -> bool {
    if secret.is_empty() {
        return true;
    }
    if value.contains(secret) || html_to_text(value).contains(secret) {
        return true;
    }
    if decode_b64url(value).is_some_and(|b| String::from_utf8_lossy(&b).contains(secret)) {
        return true;
    }
    let mut bytes = Vec::with_capacity(value.len());
    let source = value.as_bytes();
    let mut i = 0;
    while i < source.len() {
        if source[i] == b'%' && i + 2 < source.len() {
            if let (Some(a), Some(b)) = (
                (source[i + 1] as char).to_digit(16),
                (source[i + 2] as char).to_digit(16),
            ) {
                bytes.push((a * 16 + b) as u8);
                i += 3;
                continue;
            }
        }
        bytes.push(source[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).contains(secret)
}
pub(super) fn scrub_final(value: &mut Value, secret: &str) -> bool {
    match value {
        Value::String(s) => {
            *s = s.replace(secret, "•••");
            true
        }
        Value::Array(a) => a.iter_mut().all(|v| scrub_final(v, secret)),
        Value::Object(o) => {
            if o.keys().any(|k| k.contains(secret)) {
                return false;
            }
            o.values_mut().all(|v| scrub_final(v, secret))
        }
        _ => true,
    }
}

pub(super) fn contains_value_representation(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(s) => contains_representation(s, secret),
        Value::Array(a) => a.iter().any(|v| contains_value_representation(v, secret)),
        Value::Object(o) => o.iter().any(|(k, v)| {
            contains_representation(k, secret) || contains_value_representation(v, secret)
        }),
        _ => false,
    }
}

#[cfg(test)]
mod source_goldens {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/google_workspace/native_program_tests.inc.rs"
    ));
}

fn render_json<T: serde::Serialize, I: LocalRender>(value: &T, io: &mut I) -> Value {
    let projected = match serde_json::to_value(value) {
        Ok(value) => value,
        Err(_) => return tool_error(&io.refuse().to_string()),
    };
    if let Err(error) = io.inspect_curated(&projected) {
        return tool_error(&error.to_string());
    }
    // Preserve the original struct serialization order for legacy callers.
    tool_text(&serde_json::to_string_pretty(value).unwrap_or_default())
}
pub(super) fn key_contains_secret(value: &Value, secret: &str) -> bool {
    match value {
        Value::Object(o) => o
            .iter()
            .any(|(k, v)| k.contains(secret) || key_contains_secret(v, secret)),
        Value::Array(a) => a.iter().any(|v| key_contains_secret(v, secret)),
        _ => false,
    }
}

// A source-first oracle submits a recipe from another immutable template into
// an existing owner transport; the production pointer gate must refuse it.
#[cfg(test)]
pub(super) async fn submit_foreign_fixture_step<I: LocalIo>(
    io: &mut I,
    other: &NativeCallTemplate,
) -> Result<Value, GoogleApiError> {
    google_request(
        io,
        other,
        reqwest::Method::GET,
        "https://gmail.googleapis.com/gmail/v1/users/me/messages/abc",
        &[],
        None,
    )
    .await
}

#[cfg(test)]
mod tests {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/google_workspace/native_drive_document_tests.inc.rs"));
}
