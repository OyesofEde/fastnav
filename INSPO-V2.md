# FastNav v2 — open-source inspo scraped 2026-12-29

- Skyvern (AGPL, github.com/Skyvern-AI/skyvern): DOM element tree + unique_id,
  JSON action list, selector-first with AI fallback only on miss, code-caching:
  record first run, replay generated Playwright code with no LLM, fall back +
  re-record on breakage. Borrowed: ActionCache replay/self-heal. Not borrowed:
  screenshot every step, planner/validator swarm (slow, heavy).
  Sources: https://www.skyvern.com/docs/developers/browser-automation
  https://llms-technical-reviews.com/p/skyvern/
- Stagehand (MIT, Browserbase): act/observe/extract primitives, observe returns
  candidate selectors without executing, ActCache deterministic replay,
  self-heal re-infers once when selector breaks. Borrowed: observe() ranked
  candidates + confident flag. Source: https://www.quidproquo.cc/posts/ai/2026-11-18-stagehand-v4-en/
- browser-use (MIT): indexed DOM serialization, "*" marks new elements,
  previous_cached_state differential updates, element cap. Borrowed:
  diff_snapshots/render_diff with * added. Source: https://llms-technical-reviews.com/p/browser-use/
- Playwright MCP: accessibility snapshot refs, browser_find returns only
  matches, depth/target subtree snapshots, revision diffs, snapshot-mode none.
  Borrowed: find_elements/render_find. Big-page warning: full snapshot can be
  56k tokens; find/depth/target cuts it ~10-100x.
  Sources: https://playwright.dev/mcp/snapshots
  https://nightskill.web.app/docs/guides/playwright-mcp-token-usage/
- Vercel agent-browser: @e refs, ~17% smaller snapshots than Playwright MCP by
  keeping fewer nodes/detail lines. Borrowed: render_compact.
  Source: https://xndr.io/blog/agent-browser-snapshot-token-cost

Not installed anything: ideas only, stdlib implementation.
Live-browser executor still not wired: generic subagent cannot operate live
browser; parent must wire plan/ActionCache to browser task / CDP executor and
measure wall-clock there. Local numbers in BENCHMARK-V2.txt.
