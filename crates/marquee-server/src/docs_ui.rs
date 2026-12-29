//! Built-in self-contained API explorer served at `/api/docs`.
//!
//! Serves static HTML, CSS, and JavaScript assets that render the curated public OpenAPI 3.1
//! specification at `/api/v1/openapi.json` without external CDN dependencies or inline scripts.
//! Supports recursive `$ref` schema inspection, enum/type display, auto-generated JSON examples,
//! copyable `curl` snippets, and interactive requests with `X-Requested-With: Marquee` and
//! optional `X-Api-Key` or `Authorization: Bearer` headers.

use axum::{
    http::{StatusCode, header},
    response::{IntoResponse, Redirect},
};

const DOCS_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Marquee v2 API Explorer</title>
  <link rel="stylesheet" href="docs/app.css" />
</head>
<body>
  <header class="topbar">
    <div class="brand">
      <span class="brand-badge">v2</span>
      <div>
        <h1>Marquee v2 API Explorer</h1>
        <div id="subtitle" class="subtitle">Loading curated OpenAPI 3.1 specification...</div>
      </div>
    </div>
    <div class="controls">
      <input id="search" type="search" placeholder="Filter endpoints, tags, paths..." aria-label="Filter endpoints" />
      <select id="auth-mode" aria-label="Authentication header">
        <option value="x-api-key">X-Api-Key</option>
        <option value="bearer">Bearer</option>
      </select>
      <input id="apikey" type="password" placeholder="mqk_... (optional if signed in)" autocomplete="off" aria-label="API Key" />
      <a href="v1/openapi.json" target="_blank" rel="noopener"><button type="button" class="secondary">OpenAPI 3.1 JSON</button></a>
    </div>
  </header>
  <div class="layout">
    <aside id="sidebar" class="sidebar" aria-label="Endpoint groups"></aside>
    <main class="content">
      <section id="overview" class="overview-card">
        <div id="meta" class="meta">Loading OpenAPI specification...</div>
        <div class="quickstart-grid">
          <div class="qs-box">
            <div class="qs-title">Authentication</div>
            <p>Generate a scoped key in <strong>Settings → API &amp; External Apps</strong> and pass either <code>X-Api-Key: mqk_...</code> or <code>Authorization: Bearer mqk_...</code>.</p>
          </div>
          <div class="qs-box">
            <div class="qs-title">Async Jobs &amp; SSE</div>
            <p>Long-running actions return <code>202 Accepted</code> with <code>{"job_id"}</code>. Poll <code>GET /api/v1/jobs/{id}</code> or stream live events from <code>GET /api/v1/events</code>.</p>
          </div>
          <div class="qs-box">
            <div class="qs-title">Errors &amp; Arr v3</div>
            <p>Non-2xx responses return <code>{"error", "code", "request_id", "details"}</code>. Legacy Radarr/Sonarr v3 shims live under <code>/radarr/api/v3</code> and <code>/sonarr/api/v3</code>.</p>
          </div>
        </div>
      </section>
      <div id="app"></div>
    </main>
  </div>
  <script src="docs/app.js"></script>
</body>
</html>
"#;

const DOCS_JS: &str = r##"(() => {
  const app = document.getElementById('app');
  const sidebar = document.getElementById('sidebar');
  const meta = document.getElementById('meta');
  const subtitle = document.getElementById('subtitle');
  const searchInput = document.getElementById('search');
  const authModeSelect = document.getElementById('auth-mode');
  const apiKeyInput = document.getElementById('apikey');
  let spec = null;

  function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, c => ({
      '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
    }[c]));
  }

  function basePrefix() {
    return window.location.pathname.replace(/\/api\/docs\/?$/, '');
  }

  function resolveRef(schema) {
    if (!schema || typeof schema !== 'object') return null;
    if (!schema.$ref) return schema;
    const refName = schema.$ref.replace(/^#\/components\/schemas\//, '');
    const target = spec?.components?.schemas?.[refName];
    return target ? { ...target, __refName: refName } : { type: refName, __refName: refName };
  }

  function unwrapNullable(schema) {
    if (!schema || typeof schema !== 'object') return { schema, nullable: false };
    const resolved = resolveRef(schema) || schema;
    if (Array.isArray(resolved.type)) {
      const nonNull = resolved.type.filter(t => t !== 'null');
      return {
        schema: { ...resolved, type: nonNull[0] || 'any' },
        nullable: resolved.type.includes('null'),
      };
    }
    const variants = resolved.anyOf || resolved.oneOf;
    if (Array.isArray(variants) && variants.length > 0) {
      const hasNull = variants.some(v => v && v.type === 'null');
      const nonNull = variants.filter(v => !v || v.type !== 'null');
      if (hasNull && nonNull.length === 1) {
        return { schema: resolveRef(nonNull[0]) || nonNull[0], nullable: true };
      }
    }
    return { schema: resolved, nullable: Boolean(resolved.nullable) };
  }

  function schemaTypeLabel(rawSchema) {
    if (!rawSchema) return 'any';
    const { schema, nullable } = unwrapNullable(rawSchema);
    if (!schema) return 'any';
    const suf = nullable ? ' | null' : '';
    if (schema.enum) return `enum (${schema.type || 'string'})${suf}`;
    if (schema.type === 'array') return `${schemaTypeLabel(schema.items)}[]${suf}`;
    if (schema.__refName && schema.type === 'object') return `${schema.__refName}${suf}`;
    if (schema.type === 'object' && schema.additionalProperties && typeof schema.additionalProperties === 'object') {
      return `map<string, ${schemaTypeLabel(schema.additionalProperties)}>${suf}`;
    }
    if (schema.format) return `${schema.type || 'string'} (${schema.format})${suf}`;
    if (schema.allOf) return (resolveRef(schema.allOf[0])?.__refName || 'object') + suf;
    if (schema.oneOf || schema.anyOf) return 'union' + suf;
    return `${schema.type || schema.__refName || 'object'}${suf}`;
  }

  function renderSchemaTree(rawSchema, depth = 0, seen = new Set()) {
    if (!rawSchema) return '<span class="muted">No schema</span>';
    const { schema, nullable } = unwrapNullable(rawSchema);
    if (!schema) return '<span class="muted">any</span>';
    if (depth > 5) return `<span class="type-pill">${esc(schemaTypeLabel(schema))}</span>`;

    const refKey = schema.__refName;
    if (refKey && seen.has(refKey)) {
      return `<span class="type-pill">${esc(refKey)} (recursive)</span>`;
    }
    const nextSeen = refKey ? new Set([...seen, refKey]) : seen;

    if (schema.allOf && Array.isArray(schema.allOf)) {
      const mergedProps = {};
      const mergedReq = new Set();
      for (const part of schema.allOf) {
        const r = resolveRef(part);
        if (r?.properties) Object.assign(mergedProps, r.properties);
        if (Array.isArray(r?.required)) r.required.forEach(k => mergedReq.add(k));
      }
      if (Object.keys(mergedProps).length > 0) {
        return renderObjectProperties(mergedProps, mergedReq, depth, nextSeen);
      }
    }

    if (schema.type === 'object' && schema.properties) {
      const req = new Set(Array.isArray(schema.required) ? schema.required : []);
      return renderObjectProperties(schema.properties, req, depth, nextSeen);
    }

    if (schema.type === 'array' && schema.items) {
      const itemResolved = resolveRef(schema.items);
      if (itemResolved && (itemResolved.properties || itemResolved.enum || itemResolved.allOf)) {
        return `<div class="schema-array"><div class="schema-array-label">Array of <span class="type-pill">${esc(schemaTypeLabel(schema.items))}</span>${nullable ? ' <span class="opt-pill">nullable</span>' : ''}</div>${renderSchemaTree(schema.items, depth + 1, nextSeen)}</div>`;
      }
    }

    let html = `<span class="type-pill">${esc(schemaTypeLabel(rawSchema))}</span>`;
    if (Array.isArray(schema.enum) && schema.enum.length) {
      html += `<div class="enum-list">${schema.enum.map(v => `<code>${esc(JSON.stringify(v))}</code>`).join(' ')}</div>`;
    }
    if (schema.description) {
      html += `<div class="field-desc">${esc(schema.description)}</div>`;
    }
    return html;
  }

  function renderObjectProperties(properties, requiredSet, depth, seen) {
    const entries = Object.entries(properties);
    if (!entries.length) return '<span class="muted">Empty object</span>';
    let html = '<div class="schema-props">';
    for (const [name, propSchema] of entries) {
      const { schema, nullable } = unwrapNullable(propSchema);
      const isReq = requiredSet.has(name);
      const nested = schema && (
        (schema.type === 'object' && schema.properties) ||
        (schema.type === 'array' && resolveRef(schema.items)?.properties) ||
        schema.allOf
      );
      html += `<div class="schema-row">
        <div class="schema-row-head">
          <code class="prop-name">${esc(name)}</code>
          <span class="type-pill">${esc(schemaTypeLabel(propSchema))}</span>
          ${isReq ? '<span class="req-pill">required</span>' : ''}
          ${nullable ? '<span class="opt-pill">nullable</span>' : ''}
        </div>`;
      if (schema?.description) {
        html += `<div class="field-desc">${esc(schema.description)}</div>`;
      }
      if (Array.isArray(schema?.enum) && schema.enum.length) {
        html += `<div class="enum-list">${schema.enum.map(v => `<code>${esc(JSON.stringify(v))}</code>`).join(' ')}</div>`;
      }
      if (nested && depth < 3) {
        html += `<div class="schema-nested">${renderSchemaTree(propSchema, depth + 1, seen)}</div>`;
      }
      html += '</div>';
    }
    html += '</div>';
    return html;
  }

  function generateExample(rawSchema, depth = 0, seen = new Set()) {
    if (!rawSchema || depth > 4) return {};
    const { schema } = unwrapNullable(rawSchema);
    if (!schema) return null;
    if (schema.example !== undefined) return schema.example;
    if (schema.default !== undefined) return schema.default;
    if (Array.isArray(schema.enum) && schema.enum.length) return schema.enum[0];

    const refKey = schema.__refName;
    if (refKey && seen.has(refKey)) return {};
    const nextSeen = refKey ? new Set([...seen, refKey]) : seen;

    if (schema.allOf && Array.isArray(schema.allOf)) {
      const out = {};
      for (const part of schema.allOf) {
        const val = generateExample(part, depth + 1, nextSeen);
        if (val && typeof val === 'object' && !Array.isArray(val)) Object.assign(out, val);
      }
      return out;
    }
    if (schema.oneOf?.[0] || schema.anyOf?.[0]) {
      return generateExample((schema.oneOf || schema.anyOf)[0], depth + 1, nextSeen);
    }

    switch (schema.type) {
      case 'object': {
        const obj = {};
        for (const [k, v] of Object.entries(schema.properties || {})) {
          obj[k] = generateExample(v, depth + 1, nextSeen);
        }
        return obj;
      }
      case 'array':
        return schema.items ? [generateExample(schema.items, depth + 1, nextSeen)] : [];
      case 'integer':
      case 'number':
        return 0;
      case 'boolean':
        return true;
      case 'string':
        if (schema.format === 'date-time') return '2026-01-01T00:00:00Z';
        if (schema.format === 'date') return '2026-01-01';
        if (schema.format === 'uuid') return '00000000-0000-0000-0000-000000000000';
        return 'string';
      default:
        return null;
    }
  }

  function isPublicOp(op) {
    return !op.security || op.security.length === 0;
  }

  function buildCurl(method, targetPath, bodyText, isPublic) {
    const fullUrl = `${window.location.origin}${basePrefix()}${targetPath}`;
    const lines = [`curl -X ${method.toUpperCase()} "${fullUrl}"`];
    if (!isPublic) {
      const key = apiKeyInput.value.trim() || '<YOUR_API_KEY>';
      if (authModeSelect.value === 'bearer') {
        lines.push(`  -H "Authorization: Bearer ${key}"`);
      } else {
        lines.push(`  -H "X-Api-Key: ${key}"`);
      }
    }
    if (bodyText !== null) {
      lines.push(`  -H "Content-Type: application/json"`);
      const escaped = bodyText.replace(/'/g, "'\\''");
      lines.push(`  -d '${escaped}'`);
    }
    return lines.join(' \\\n');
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
        const hay = `${method} ${path} ${summary} ${op.description || ''} ${tags.join(' ')}`.toLowerCase();
        if (q && !hay.includes(q)) continue;
        total++;
        const tag = tags[0];
        if (!groups.has(tag)) groups.set(tag, []);
        groups.get(tag).push({ method, path, op, summary });
      }
    }

    const schemaCount = Object.keys(spec.components?.schemas || {}).length;
    subtitle.textContent = `${spec.info?.title || 'Marquee v2 External API'} · v${spec.info?.version || ''}`;
    meta.innerHTML =
      `<span><strong>${esc(spec.info?.title)}</strong> v${esc(spec.info?.version)}</span>` +
      `<span><strong>${total}</strong> endpoints</span>` +
      `<span><strong>${groups.size}</strong> groups</span>` +
      `<span><strong>${schemaCount}</strong> schemas</span>`;

    sidebar.innerHTML = `<div class="nav-title">Endpoints</div><a class="nav-link" href="#overview">Overview &amp; Auth</a>`;
    app.innerHTML = '';

    for (const [tag, items] of groups.entries()) {
      const slug = `tag-${tag.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`;
      const navLink = document.createElement('a');
      navLink.className = 'nav-link';
      navLink.href = `#${slug}`;
      navLink.innerHTML = `<span>${esc(tag)}</span><span class="nav-count">${items.length}</span>`;
      sidebar.appendChild(navLink);

      const section = document.createElement('section');
      section.className = 'tag-group';
      section.id = slug;
      const tagMeta = (spec.tags || []).find(t => t.name === tag);
      section.innerHTML = `<div class="tag-header"><h2 class="tag-title">${esc(tag)} <span class="muted">(${items.length})</span></h2>${tagMeta?.description ? `<p class="tag-desc">${esc(tagMeta.description)}</p>` : ''}</div>`;

      for (const item of items) {
        const card = document.createElement('div');
        card.className = 'endpoint';
        const opPublic = isPublicOp(item.op);
        const authBadge = opPublic
          ? '<span class="auth-pill auth-public">Public</span>'
          : '<span class="auth-pill auth-key">API Key / Bearer</span>';

        const head = document.createElement('div');
        head.className = 'ep-head';
        head.innerHTML =
          `<span class="method m-${item.method}">${item.method}</span>` +
          `<span class="ep-path">${esc(item.path)}</span>` +
          `<span class="ep-desc">${esc(item.summary)}</span>` +
          authBadge;

        const body = document.createElement('div');
        body.className = 'ep-body';

        const params = item.op.parameters || [];
        let paramsHtml = '';
        if (params.length) {
          paramsHtml = `<div class="sub-block"><div class="sub-title">Parameters</div><div class="param-table">` +
            params.map(p => `<div class="param-row">
              <code>${esc(p.name)}</code>
              <span class="opt-pill">${esc(p.in)}</span>
              <span class="type-pill">${esc(schemaTypeLabel(p.schema))}</span>
              ${p.required ? '<span class="req-pill">required</span>' : ''}
              <span class="field-desc">${esc(p.description || '')}</span>
            </div>`).join('') + `</div></div>`;
        }

        const reqSchema = item.op.requestBody?.content?.['application/json']?.schema;
        const hasBody = Boolean(item.op.requestBody);
        let reqSchemaHtml = '';
        let defaultBodyText = '';
        if (reqSchema) {
          reqSchemaHtml = `<div class="sub-block"><div class="sub-title">Request Body (application/json)</div>${renderSchemaTree(reqSchema)}</div>`;
          defaultBodyText = JSON.stringify(generateExample(reqSchema), null, 2);
        } else if (hasBody) {
          defaultBodyText = '{}';
        }

        const responses = item.op.responses || {};
        const respCodes = Object.keys(responses);
        let respHtml = '';
        if (respCodes.length) {
          const tabs = respCodes.map((code, idx) =>
            `<button type="button" class="resp-tab ${idx === 0 ? 'active' : ''}" data-code="${esc(code)}">${esc(code)}</button>`
          ).join('');
          const panels = respCodes.map((code, idx) => {
            const r = responses[code];
            const rSchema = r?.content?.['application/json']?.schema;
            return `<div class="resp-panel ${idx === 0 ? '' : 'hidden'}" data-code="${esc(code)}">
              <div class="field-desc">${esc(r?.description || '')}</div>
              ${rSchema ? renderSchemaTree(rSchema) : '<div class="muted">No JSON body</div>'}
            </div>`;
          }).join('');
          respHtml = `<div class="sub-block"><div class="sub-title">Responses</div><div class="resp-tabs">${tabs}</div>${panels}</div>`;
        }

        body.innerHTML =
          `${item.op.description && item.op.description !== item.summary ? `<p class="op-desc">${esc(item.op.description)}</p>` : ''}` +
          paramsHtml +
          reqSchemaHtml +
          respHtml +
          `<div class="sub-block">
            <div class="sub-title">Try It Out</div>
            <div class="row">
              <input class="try-path" value="${esc(item.path)}" aria-label="Request path" />
              <button type="button" class="try-btn">Send ${item.method.toUpperCase()}</button>
            </div>
            ${hasBody ? `<textarea class="try-body" aria-label="JSON request body">${esc(defaultBodyText)}</textarea>` : ''}
            <div class="curl-box">
              <div class="curl-head">
                <span class="sub-title">cURL</span>
                <button type="button" class="secondary copy-curl">Copy</button>
              </div>
              <pre class="curl-out"></pre>
            </div>
            <pre class="try-out hidden"></pre>
          </div>`;

        const pathInput = body.querySelector('.try-path');
        const bodyInput = body.querySelector('.try-body');
        const curlOut = body.querySelector('.curl-out');
        const updateCurl = () => {
          curlOut.textContent = buildCurl(
            item.method,
            pathInput.value.trim(),
            bodyInput ? bodyInput.value : null,
            opPublic
          );
        };
        updateCurl();

        pathInput.addEventListener('input', updateCurl);
        if (bodyInput) bodyInput.addEventListener('input', updateCurl);
        body.querySelector('.copy-curl').addEventListener('click', async (ev) => {
          updateCurl();
          try {
            await navigator.clipboard.writeText(curlOut.textContent);
            const btn = ev.currentTarget;
            btn.textContent = 'Copied';
            setTimeout(() => { btn.textContent = 'Copy'; }, 1200);
          } catch {}
        });

        body.querySelectorAll('.resp-tab').forEach(btn => {
          btn.addEventListener('click', () => {
            const code = btn.getAttribute('data-code');
            body.querySelectorAll('.resp-tab').forEach(b => b.classList.toggle('active', b === btn));
            body.querySelectorAll('.resp-panel').forEach(p => p.classList.toggle('hidden', p.getAttribute('data-code') !== code));
          });
        });

        head.addEventListener('click', () => {
          card.classList.toggle('open');
          if (card.classList.contains('open')) updateCurl();
        });

        body.querySelector('.try-btn').addEventListener('click', async () => {
          const out = body.querySelector('.try-out');
          out.classList.remove('hidden');
          out.textContent = 'Sending...';
          const started = performance.now();
          try {
            const targetPath = pathInput.value.trim();
            const headers = { 'X-Requested-With': 'Marquee' };
            const key = apiKeyInput.value.trim();
            if (key) {
              if (authModeSelect.value === 'bearer') {
                headers['Authorization'] = `Bearer ${key}`;
              } else {
                headers['X-Api-Key'] = key;
              }
            }
            const opts = { method: item.method.toUpperCase(), headers, credentials: 'same-origin' };
            if (hasBody && bodyInput) {
              headers['Content-Type'] = 'application/json';
              opts.body = bodyInput.value;
            }
            const res = await fetch(`${basePrefix()}${targetPath}`, opts);
            const elapsed = Math.round(performance.now() - started);
            const text = await res.text();
            let formatted = text;
            try { formatted = JSON.stringify(JSON.parse(text), null, 2); } catch {}
            out.textContent = `HTTP ${res.status} ${res.statusText} (${elapsed} ms)\n\n${formatted}`;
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

    if (!groups.size) {
      app.innerHTML = '<div class="empty">No endpoints match your filter.</div>';
    }
  }

  searchInput.addEventListener('input', render);
  authModeSelect.addEventListener('change', () => {
    document.querySelectorAll('.endpoint.open .try-path').forEach(el => el.dispatchEvent(new Event('input')));
  });
  apiKeyInput.addEventListener('input', () => {
    document.querySelectorAll('.endpoint.open .try-path').forEach(el => el.dispatchEvent(new Event('input')));
  });

  fetch('v1/openapi.json', { credentials: 'same-origin' })
    .then(r => r.json())
    .then(data => { spec = data; render(); })
    .catch(err => {
      subtitle.textContent = 'Failed to load specification';
      meta.textContent = `Failed to load OpenAPI spec: ${err}`;
    });
})();
"##;

const DOCS_CSS: &str = r#":root {
  color-scheme: dark;
  --bg: #0a0d14;
  --surface: #111622;
  --card: #151c2c;
  --border: #243047;
  --text: #e6edf7;
  --muted: #94a3b8;
  --accent: #60a5fa;
  --code-bg: #070a10;
}
* { box-sizing: border-box; }
body { margin: 0; font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; background: var(--bg); color: var(--text); line-height: 1.45; }
.topbar { position: sticky; top: 0; z-index: 20; background: rgba(10, 13, 20, 0.94); backdrop-filter: blur(10px); border-bottom: 1px solid var(--border); padding: 12px 20px; display: flex; flex-wrap: wrap; gap: 12px; align-items: center; justify-content: space-between; }
.brand { display: flex; align-items: center; gap: 10px; }
.brand-badge { background: #1d4ed8; color: #dbeafe; font-weight: 700; font-size: 11px; padding: 3px 7px; border-radius: 6px; letter-spacing: 0.04em; text-transform: uppercase; }
h1 { margin: 0; font-size: 17px; letter-spacing: -0.01em; }
.subtitle { font-size: 12px; color: var(--muted); }
.controls { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
input, button, select { background: var(--card); color: var(--text); border: 1px solid var(--border); border-radius: 7px; padding: 7px 10px; font-size: 13px; }
input:focus, select:focus, textarea:focus { outline: 1px solid var(--accent); border-color: var(--accent); }
button { cursor: pointer; background: #1d4ed8; border-color: #2563eb; font-weight: 600; }
button:hover { filter: brightness(1.08); }
button.secondary { background: var(--card); border-color: var(--border); font-weight: 500; }
.layout { display: grid; grid-template-columns: 230px minmax(0, 1fr); max-width: 1440px; margin: 0 auto; min-height: calc(100dvh - 60px); }
.sidebar { border-right: 1px solid var(--border); padding: 16px 12px; position: sticky; top: 60px; height: calc(100dvh - 60px); overflow-y: auto; background: var(--surface); }
.nav-title { font-size: 11px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.08em; color: var(--muted); padding: 0 8px 8px; }
.nav-link { display: flex; align-items: center; justify-content: space-between; gap: 8px; color: var(--text); text-decoration: none; font-size: 13px; padding: 6px 8px; border-radius: 6px; }
.nav-link:hover { background: var(--card); color: var(--accent); }
.nav-count { font-size: 11px; color: var(--muted); background: var(--bg); padding: 1px 6px; border-radius: 99px; }
.content { padding: 20px 24px 48px; min-width: 0; }
.overview-card { background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 16px; margin-bottom: 24px; }
.meta { color: var(--muted); font-size: 13px; display: flex; gap: 16px; flex-wrap: wrap; margin-bottom: 14px; }
.quickstart-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(220px, 1fr)); gap: 12px; }
.qs-box { background: var(--card); border: 1px solid var(--border); border-radius: 8px; padding: 12px; font-size: 12.5px; color: var(--muted); }
.qs-box p { margin: 4px 0 0; }
.qs-title { font-size: 12px; font-weight: 700; color: var(--text); text-transform: uppercase; letter-spacing: 0.05em; }
.tag-group { margin-bottom: 28px; scroll-margin-top: 76px; }
.tag-header { border-bottom: 1px solid var(--border); padding-bottom: 8px; margin-bottom: 12px; }
.tag-title { font-size: 16px; font-weight: 700; margin: 0; color: #dbeafe; }
.tag-desc { margin: 4px 0 0; font-size: 12.5px; color: var(--muted); }
.endpoint { background: var(--card); border: 1px solid var(--border); border-radius: 9px; margin-bottom: 8px; overflow: hidden; }
.ep-head { display: flex; gap: 10px; align-items: center; padding: 10px 14px; cursor: pointer; flex-wrap: wrap; }
.ep-head:hover { background: rgba(96, 165, 250, 0.05); }
.method { font-size: 11px; font-weight: 700; padding: 3px 7px; border-radius: 6px; min-width: 58px; text-align: center; text-transform: uppercase; letter-spacing: 0.03em; }
.m-get { background: #065f46; color: #a7f3d0; }
.m-post { background: #1e40af; color: #bfdbfe; }
.m-put { background: #92400e; color: #fde68a; }
.m-patch { background: #5b21b6; color: #ddd6fe; }
.m-delete { background: #991b1b; color: #fecaca; }
.ep-path { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 13px; word-break: break-all; }
.ep-desc { color: var(--muted); font-size: 12.5px; flex: 1; min-width: 140px; }
.auth-pill { font-size: 11px; padding: 2px 7px; border-radius: 99px; font-weight: 600; white-space: nowrap; }
.auth-key { background: #1e293b; color: #93c5fd; border: 1px solid #334155; }
.auth-public { background: #052e16; color: #86efac; border: 1px solid #166534; }
.ep-body { display: none; border-top: 1px solid var(--border); padding: 14px 16px; font-size: 13px; background: var(--surface); }
.endpoint.open .ep-body { display: block; }
.op-desc { margin: 0 0 12px; color: var(--muted); font-size: 13px; }
.sub-block { margin-bottom: 16px; }
.sub-block:last-child { margin-bottom: 0; }
.sub-title { font-size: 11.5px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.06em; color: #cbd5e1; margin-bottom: 8px; }
.param-table { display: flex; flex-direction: column; gap: 6px; }
.param-row { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; background: var(--card); border: 1px solid var(--border); border-radius: 6px; padding: 6px 10px; }
.schema-props { display: flex; flex-direction: column; gap: 6px; }
.schema-row { background: var(--card); border: 1px solid var(--border); border-radius: 6px; padding: 7px 10px; }
.schema-row-head { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }
.schema-nested { margin-top: 8px; padding-left: 10px; border-left: 2px solid var(--border); }
.schema-array-label { font-size: 12px; color: var(--muted); margin-bottom: 6px; }
.prop-name { font-weight: 600; color: #f8fafc; }
.type-pill { font-family: ui-monospace, monospace; font-size: 11.5px; color: #93c5fd; background: var(--code-bg); border: 1px solid var(--border); padding: 1px 6px; border-radius: 5px; }
.req-pill { font-size: 10.5px; font-weight: 700; color: #fca5a5; background: rgba(153, 27, 27, 0.35); padding: 1px 6px; border-radius: 5px; }
.opt-pill { font-size: 10.5px; color: var(--muted); background: var(--bg); padding: 1px 6px; border-radius: 5px; border: 1px solid var(--border); }
.enum-list { margin-top: 4px; display: flex; flex-wrap: wrap; gap: 4px; }
.field-desc { color: var(--muted); font-size: 12px; margin-top: 3px; }
.muted { color: var(--muted); }
.resp-tabs { display: flex; gap: 6px; flex-wrap: wrap; margin-bottom: 8px; }
.resp-tab { background: var(--card); border: 1px solid var(--border); color: var(--muted); padding: 4px 10px; font-size: 12px; border-radius: 6px; }
.resp-tab.active { background: #1e3a8a; border-color: #3b82f6; color: #eff6ff; }
.resp-panel.hidden, .try-out.hidden { display: none; }
code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12px; background: var(--code-bg); padding: 1px 5px; border-radius: 4px; }
pre { background: var(--code-bg); border: 1px solid var(--border); border-radius: 8px; padding: 10px 12px; overflow: auto; max-height: 360px; font-size: 12px; margin: 6px 0 0; }
textarea { width: 100%; min-height: 110px; background: var(--code-bg); color: var(--text); border: 1px solid var(--border); border-radius: 8px; padding: 10px; font-family: ui-monospace, monospace; font-size: 12px; }
.row { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; margin: 8px 0; }
.try-path { flex: 1; min-width: 240px; font-family: ui-monospace, monospace; }
.curl-box { margin-top: 10px; }
.curl-head { display: flex; align-items: center; justify-content: space-between; }
.empty { text-align: center; color: var(--muted); padding: 40px 16px; border: 1px dashed var(--border); border-radius: 10px; }
@media (max-width: 860px) {
  .layout { grid-template-columns: 1fr; }
  .sidebar { position: static; height: auto; border-right: 0; border-bottom: 1px solid var(--border); display: flex; flex-wrap: wrap; gap: 4px; padding: 10px; }
  .nav-title { width: 100%; padding-bottom: 4px; }
  .content { padding: 16px; }
}
"#;

pub async fn api_docs_html() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        DOCS_HTML,
    )
}

pub async fn api_docs_trailing_slash_redirect() -> impl IntoResponse {
    Redirect::permanent("../docs")
}

pub async fn api_docs_css() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        DOCS_CSS,
    )
}

pub async fn api_docs_js() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        DOCS_JS,
    )
}
