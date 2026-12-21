//! Built-in self-contained API explorer served at `/api/docs`.
//!
//! Serves static HTML, CSS, and JavaScript assets that render `/api/v1/openapi.json` without
//! external CDN dependencies. Requests sent from the explorer attach `X-Requested-With: Marquee`
//! and optional `X-Api-Key` headers to comply with the server's CSRF and auth middleware.

use axum::{
    http::{StatusCode, header},
    response::{IntoResponse, Redirect},
};

const DOCS_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Marquee v2 API Docs</title>
  <link rel="stylesheet" href="docs/app.css" />
</head>
<body>
  <header>
    <div>
      <h1>Marquee v2 API Explorer</h1>
    </div>
    <div class="controls">
      <input id="search" type="search" placeholder="Filter endpoints..." />
      <input id="apikey" type="password" placeholder="X-Api-Key (optional)" />
      <a href="v1/openapi.json" target="_blank"><button type="button" class="secondary">OpenAPI 3.1 JSON</button></a>
    </div>
  </header>
  <main>
    <div id="meta" class="meta">Loading OpenAPI specification...</div>
    <div id="app"></div>
  </main>
  <script src="docs/app.js"></script>
</body>
</html>
"#;

const DOCS_JS: &str = r#"(() => {
  const app = document.getElementById('app');
  const meta = document.getElementById('meta');
  const searchInput = document.getElementById('search');
  const apiKeyInput = document.getElementById('apikey');
  let spec = null;

  function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
  }

  function render() {
    if (!spec) return;
    const q = (searchInput.value || '').trim().toLowerCase();
    const groups = new Map();
    const paths = spec.paths || {};
    let total = 0;

    for (const [path, ops] of Object.entries(paths)) {
      for (const method of ['get', 'post', 'put', 'patch', 'delete']) {
        const op = ops[method];
        if (!op) continue;
        const summary = op.summary || op.description || op.operationId || '';
        const tags = (op.tags && op.tags.length) ? op.tags : ['Other'];
        const hay = `${method} ${path} ${summary} ${tags.join(' ')}`.toLowerCase();
        if (q && !hay.includes(q)) continue;
        total++;
        const tag = tags[0];
        if (!groups.has(tag)) groups.set(tag, []);
        groups.get(tag).push({ method, path, op, summary });
      }
    }

    meta.innerHTML = `<span><strong>${esc(spec.info?.title)}</strong> v${esc(spec.info?.version)}</span>` +
      `<span>Showing ${total} endpoints</span>` +
      `<span>Arr v3 bridges: <code>/api/v3</code>, <code>/radarr/api/v3</code>, <code>/sonarr/api/v3</code>, <code>/arr/library/{id}/api/v3</code></span>`;

    app.innerHTML = '';
    for (const [tag, items] of groups.entries()) {
      const section = document.createElement('section');
      section.className = 'tag-group';
      section.innerHTML = `<h2 class="tag-title">${esc(tag)} (${items.length})</h2>`;
      for (const item of items) {
        const card = document.createElement('div');
        card.className = 'endpoint';
        const head = document.createElement('div');
        head.className = 'ep-head';
        head.innerHTML = `<span class="method m-${item.method}">${item.method}</span>` +
          `<span class="ep-path">${esc(item.path)}</span>` +
          `<span class="ep-desc">${esc(item.summary)}</span>`;
        const body = document.createElement('div');
        body.className = 'ep-body';

        const params = item.op.parameters || [];
        let paramsHtml = '';
        if (params.length) {
          paramsHtml = '<div><strong>Parameters:</strong> ' +
            params.map(p => `<code>${esc(p.name)}</code> (${esc(p.in)}${p.required ? ', required' : ''})`).join(', ') +
            '</div>';
        }
        const hasBody = Boolean(item.op.requestBody);
        body.innerHTML = `${paramsHtml}
          <div class="row">
            <input class="try-path" value="${esc(item.path)}" />
            <button type="button" class="try-btn">Send ${item.method.toUpperCase()}</button>
          </div>
          ${hasBody ? '<textarea class="try-body" placeholder="JSON request body">{}</textarea>' : ''}
          <pre class="try-out hidden"></pre>`;

        head.addEventListener('click', () => card.classList.toggle('open'));
        body.querySelector('.try-btn').addEventListener('click', async () => {
          const out = body.querySelector('.try-out');
          out.classList.remove('hidden');
          out.textContent = 'Sending...';
          try {
            const targetPath = body.querySelector('.try-path').value.trim();
            const basePrefix = window.location.pathname.replace(/\/api\/docs\/?$/, '');
            const headers = { 'X-Requested-With': 'Marquee' };
            const key = apiKeyInput.value.trim();
            if (key) headers['X-Api-Key'] = key;
            const opts = { method: item.method.toUpperCase(), headers, credentials: 'same-origin' };
            if (hasBody) {
              headers['Content-Type'] = 'application/json';
              opts.body = body.querySelector('.try-body').value;
            }
            const res = await fetch(`${basePrefix}${targetPath}`, opts);
            const text = await res.text();
            let formatted = text;
            try { formatted = JSON.stringify(JSON.parse(text), null, 2); } catch {}
            out.textContent = `HTTP ${res.status} ${res.statusText}\n\n${formatted}`;
          } catch (err) {
            out.textContent = `Error: ${err}`;
          }
        });

        card.appendChild(head);
        card.appendChild(body);
        section.appendChild(card);
      }
      app.appendChild(section);
    }
  }

  searchInput.addEventListener('input', render);

  fetch('v1/openapi.json', { credentials: 'same-origin' })
    .then(r => r.json())
    .then(data => { spec = data; render(); })
    .catch(err => { meta.textContent = `Failed to load OpenAPI spec: ${err}`; });
})();
"#;

const DOCS_CSS: &str = r#":root { color-scheme: dark; --bg:#0b0f17; --card:#121826; --border:#233047; --text:#e5ecf6; --muted:#94a3b8; --accent:#60a5fa; }
* { box-sizing: border-box; }
body { margin:0; font-family: system-ui, -apple-system, sans-serif; background:var(--bg); color:var(--text); }
header { position:sticky; top:0; z-index:10; background:rgba(11,15,23,.95); backdrop-filter:blur(8px); border-bottom:1px solid var(--border); padding:14px 20px; display:flex; flex-wrap:wrap; gap:12px; align-items:center; justify-content:space-between; }
h1 { margin:0; font-size:18px; }
.controls { display:flex; flex-wrap:wrap; gap:8px; align-items:center; }
input, button, select { background:var(--card); color:var(--text); border:1px solid var(--border); border-radius:8px; padding:7px 10px; font-size:13px; }
button { cursor:pointer; background:#1d4ed8; border-color:#2563eb; font-weight:600; }
button.secondary { background:var(--card); border-color:var(--border); font-weight:500; }
main { max-width:1200px; margin:0 auto; padding:20px; }
.meta { color:var(--muted); font-size:13px; margin-bottom:16px; display:flex; gap:16px; flex-wrap:wrap; }
.meta a { color:var(--accent); text-decoration:none; }
.tag-group { margin-bottom:24px; }
.tag-title { font-size:15px; font-weight:700; margin:0 0 10px; color:#cbd5e1; border-bottom:1px solid var(--border); padding-bottom:6px; }
.endpoint { background:var(--card); border:1px solid var(--border); border-radius:10px; margin-bottom:8px; overflow:hidden; }
.ep-head { display:flex; gap:10px; align-items:center; padding:10px 14px; cursor:pointer; }
.method { font-size:11px; font-weight:700; padding:3px 7px; border-radius:6px; min-width:56px; text-align:center; text-transform:uppercase; }
.m-get { background:#065f46; color:#a7f3d0; }
.m-post { background:#1e40af; color:#bfdbfe; }
.m-put { background:#92400e; color:#fde68a; }
.m-patch { background:#5b21b6; color:#ddd6fe; }
.m-delete { background:#991b1b; color:#fecaca; }
.ep-path { font-family: ui-monospace, SFMono-Regular, monospace; font-size:13px; word-break:break-all; }
.ep-desc { color:var(--muted); font-size:12px; margin-left:auto; }
.ep-body { display:none; border-top:1px solid var(--border); padding:14px; font-size:13px; }
.endpoint.open .ep-body { display:block; }
pre { background:#070a10; border:1px solid var(--border); border-radius:8px; padding:10px; overflow:auto; max-height:320px; font-size:12px; }
textarea { width:100%; min-height:84px; background:#070a10; color:var(--text); border:1px solid var(--border); border-radius:8px; padding:8px; font-family: ui-monospace, monospace; font-size:12px; }
.row { display:flex; gap:8px; align-items:center; flex-wrap:wrap; margin:8px 0; }
.try-path { flex:1; min-width:260px; }
.try-out.hidden { display:none; }
"#;

pub async fn api_docs_html() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        DOCS_HTML,
    )
}

pub async fn api_docs_trailing_slash_redirect() -> impl IntoResponse {
    Redirect::permanent("../docs")
}

pub async fn api_docs_css() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        DOCS_CSS,
    )
}

pub async fn api_docs_js() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        DOCS_JS,
    )
}
