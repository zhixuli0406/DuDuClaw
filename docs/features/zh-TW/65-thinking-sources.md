# 思考內容從哪裡來

各個 runtime 怎麼把 AI 員工的思考回報給[思考過程顯示](64-thinking-display.md)。每一筆回報都先經過同一個每輪閘門（遮蔽、截短、CONTRACT 與輸出防護檢查）才會有人看到。這裡的任何設定都不會改變模型想多少、也不會改變一輪的費用，費用只看 `[model] effort`。

只有在讀這一輪的人可以看思考文字時（已登入的 WebChat 使用者、顯示設為 `summary`），runtime 才會改它送出的請求。排程、派工、心跳，以及讀者只能看計時的對話，送出的指令列與請求內容和以前完全一樣。

| Runtime | 顯示什麼 | 請求什麼時候會改 | 工具間說明 |
|---|---|---|---|
| Claude CLI | 即時思考文字（CLI 有給時）、持續更新的 token 估計、被加密的區塊、整輪思考 token 總數 | 只有讀者能看文字時才加 `--include-partial-messages`；Claude Code ≥ 2.1.317（暫定門檻）或版本未知時，另加 `--thinking-display summarized` 要求摘要；本版本在 Linux 受保護模式不要求思考摘要 | 主執行緒的 assistant 文字移除思考標籤後暫存，工具呼叫時先經出站閘送出再送步驟；result 丟棄待送的答案。summarized thinking 中的長說明沿用既有思考來源 |
| Codex CLI | 每個完成的 `reasoning` JSONL 項目到達即送推理摘要；執行後補推理 token | 只有讀者能看文字時才加 `-c model_reasoning_summary=auto` | 已完成且標記 `phase=commentary` 或 `channel=analysis` 的 `agent_message`，經說明出站閘送出 |
| OpenAI 相容 API（DeepSeek、Qwen、vLLM、OpenRouter 等） | 模型原文推理（`reasoning_content`、`reasoning`，或答案開頭的 `<think>…</think>`）；去識別化開啟時才顯示文字 | 沒有文字讀者時一律不改；有的話工具迴圈改用串流，推理邊寫邊出現 | 支援：工具迴圈輸出工具呼叫前的說明、工具名稱與輸入摘要，以及步驟開始／結束事件 |
| Anthropic Direct API | 思考摘要、未提供摘要與被加密的區塊，呼叫結束後出現 | 只有讀者能看文字、而且模型本來每次都會思考（Opus 5／5.5、Sonnet 5／5.5、Haiku 5.5、Fable、Mythos）時，才要求摘要顯示，費用不變 | 支援：工具迴圈輸出工具呼叫前的說明、工具名稱與輸入摘要，以及步驟開始／結束事件 |
| Grok CLI | 沒有（只有計時） | 不改 | 沒有說明來源 |

## 細節

- **Claude CLI。** 現在會向支援的 CLI 明確要求摘要；模型仍未回傳思考文字時，畫面才顯示「此模型未提供思考摘要」。較新的 CLI 會送 `system`／`thinking_tokens` 進度框，就算沒有文字也有 token 估計。部分訊息（partial message）那幾行由思考解析器吃掉，不會進任務樹、預警、操作員結果擷取，也不會進答案，所以答案不會被算兩次。簽章與被加密的思考資料不會離開 CLI 解析器。開了 `DUDUCLAW_STREAM_DEBUG=1` 時，`claude_stream.log` 裡每一行 `thinking_delta` 會記成 `{"type":"stream_event","elided":"thinking_delta"}`，不記內容；部分訊息行也不會進失敗診斷。 CLI 版本依執行檔路徑與修改時間快取；思考門檻在受保護模式不探測版本，視為未知；CLI 選擇仍保留獨立的版本探測。若 CLI 尚未輸出任何 stream-json 就以非零狀態結束，且錯誤指出不認得 `--thinking-display`，同一次呼叫會使用同一帳號、移除該選項重跑一次，不會因此觸發帳號冷卻或輪替。該執行檔路徑會標記為不支援，直到 gateway 重新啟動；已知低於門檻的版本直接略過選項。最低支援版本與實際錯誤字串仍待真實 CLI 驗證。Linux 受保護模式目前使用 root-owned 啟動計畫，不採用此處組出的 argv；本次尚未加入透過該計畫要求 CLI 摘要的支援。

- **Codex CLI。** 每行已完成的推理項目到達時立即送出，執行結束後只補 token 用量，不重播摘要。命令開始、完成或失敗時送出步驟，命令摘要上限為 120 字。最終答案解析維持原樣。Linux 受保護 runtime 仍回傳完整輸出緩衝區，尚未使用這個即時 producer。
- **OpenAI 相容 API。** 開源模型回的是它自己的推理原文，所以只有開啟去識別化時才顯示文字，沒開時只顯示秒數、token 與提示。回覆會移除開頭的 `<think>`、`<thinking>`、`<reasoning>` 區塊（含未完成的區塊）與已知的 Harmony analysis 頻道標記。若對話範本已提供開頭標籤，也會移除孤立結尾標籤之前的內容。引號或程式碼範例會保留；未加引號的結尾標籤說明可能被誤判而少掉前文。沒有標記的一般文字無法可靠判定為思考。工具迴圈的訊息（含推理段落）照供應商回傳的原樣送回模型。供應商不接受串流時改回一般呼叫，對話照常完成；串流答案沒有附用量時，用估計值記帳，並在 `cost_telemetry.db` 標 `usage_estimated = 1`。
- **Anthropic Direct API 與操作員工具迴圈。** 每次呼叫後回報摘要。簽章與 `redacted_thinking` 資料原樣送回模型，從不顯示。

尚未用真額度驗證：目前的模型在 `claude -p` 下會不會回非空的思考文字、`codex exec` 在真帳號上何時送出推理項目。解析器是用固定測資與假 CLI 測過的。

所有共用頻道回覆都會排除思考區塊。沒有正式結果時，只採用最後一段 assistant 文字；公開訪客不會收到 Claude 的後備旁白或逾時片段。網頁對話與公開客服在沒有可顯示的答案時（含解析器回報空回覆），整個回合共用一次重試額度；其他頻道不增加重試。啟動閘門拒絕、取消或預算拒絕不會觸發這次重試。未能重現回報的情況，本次為防護性修正，尚未確認根因。重試會再次呼叫模型，可能增加用量費用。

Google Chat 不會把思考摘要附加到回答中。既有思考設定最多讓內部發話者（管理員，或已驗證且直接綁定該員工的帳號）看到一行思考時間；其他人不顯示思考頁尾，即使 `channel_audience = "all"` 也一樣。群組空間亦適用。尚未在真實 Google Chat 用戶端驗證。
