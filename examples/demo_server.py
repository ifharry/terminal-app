#!/usr/bin/env python3
"""Responsive interactive demo webserver for testing terminal-app on mobile & desktop in Rex."""
import http.server
import sys

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8787

HTML = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>terminal-app · Responsive Chrome in Rex</title>
  <style>
    :root {
      --bg: #0d1117; --card: #161b22; --border: #30363d;
      --fg: #e6edf3; --muted: #8b949e; --accent: #58a6ff; --green: #3fb950;
    }
    * { box-sizing: border-box; }
    body {
      margin: 0; padding: 20px; font-family: system-ui, -apple-system, sans-serif;
      background: var(--bg); color: var(--fg); line-height: 1.45;
    }
    .wrap { max-width: 820px; margin: 0 auto; }
    .top { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin-bottom: 10px; }
    .badge {
      display: inline-block; padding: 4px 10px; border-radius: 999px;
      background: #1f6feb33; color: #79c0ff; font-size: 12px; font-weight: 700;
      letter-spacing: 0.04em; text-transform: uppercase;
    }
    .badge.mobile { background: #23863633; color: #7ee787; }
    .badge.tablet { background: #d2992233; color: #f2cc60; }
    h1 { margin: 6px 0 6px; font-size: 26px; }
    p.sub { margin: 0 0 18px; color: var(--muted); font-size: 15px; }
    .grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 14px; }
    .card {
      background: var(--card); border: 1px solid var(--border);
      border-radius: 14px; padding: 16px;
    }
    .card h2 { margin: 0 0 8px; font-size: 14px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.04em; }
    button {
      width: 100%; background: var(--accent); color: #0b1018; border: 0; border-radius: 10px;
      padding: 12px 16px; font-weight: 700; font-size: 16px; cursor: pointer;
    }
    button:active { transform: scale(0.98); }
    input[type="text"] {
      width: 100%; padding: 11px 12px; border-radius: 10px; border: 1px solid var(--border);
      background: #0d1117; color: var(--fg); font-size: 16px;
    }
    .metric { font-size: 28px; font-weight: 800; color: var(--green); font-variant-numeric: tabular-nums; }
    .kv { font-size: 13px; color: var(--muted); margin-top: 6px; }
    .kv strong { color: var(--fg); }
    .hint { margin-top: 18px; font-size: 13px; color: var(--muted); }
    code { background: #21262d; padding: 2px 6px; border-radius: 5px; color: #f0f6fc; }

    /* Responsive Tablet */
    @media (max-width: 780px) {
      .grid { grid-template-columns: repeat(2, 1fr); }
    }
    /* Responsive Mobile (iPhone / narrow split) */
    @media (max-width: 540px) {
      body { padding: 14px; }
      h1 { font-size: 22px; }
      p.sub { font-size: 14px; margin-bottom: 14px; }
      .grid { grid-template-columns: 1fr; gap: 12px; }
      .card { padding: 14px; }
      .metric { font-size: 26px; }
    }
  </style>
</head>
<body>
  <div class="wrap">
    <div class="top">
      <span class="badge" id="modeBadge">DETECTING...</span>
      <span class="badge" id="vpBadge">-- × --</span>
    </div>
    <h1>terminal-app is live!</h1>
    <p class="sub">Auto-resized responsive Chrome running headlessly on Linux inside your Rex pane.</p>

    <div class="grid">
      <div class="card">
        <h2>Tap / Click Test</h2>
        <div class="metric" id="count">0 taps</div>
        <div style="margin-top: 12px;">
          <button id="btn" onclick="bump()">Tap / Click me</button>
        </div>
      </div>

      <div class="card">
        <h2>Keyboard Test</h2>
        <input id="box" type="text" placeholder="Type inside Rex..." oninput="mirror(this.value)" />
        <div id="echo" style="margin-top: 10px; font-size: 14px; color: #79c0ff;">Ready for input</div>
      </div>

      <div class="card">
        <h2>Viewport & Clock</h2>
        <div class="metric" id="clock">--:--:--</div>
        <div class="kv">CSS viewport: <strong id="cssVp">--</strong></div>
        <div class="kv">Device pixel ratio: <strong id="dpr">--</strong></div>
      </div>
    </div>

    <p class="hint">
      Switch between iPhone &amp; MacBook or resize splits — the viewport automatically adapts! Press <code>Ctrl+Q</code> to close.
    </p>
  </div>

  <script>
    let clicks = 0;
    function bump() {
      clicks++;
      document.getElementById('count').textContent = clicks + (clicks === 1 ? ' tap' : ' taps');
    }
    function mirror(v) {
      document.getElementById('echo').textContent = v ? 'Typed: ' + v : 'Ready for input';
    }
    function tick() {
      const w = window.innerWidth, h = window.innerHeight, dpr = window.devicePixelRatio || 1;
      document.getElementById('clock').textContent = new Date().toLocaleTimeString();
      document.getElementById('cssVp').textContent = w + ' × ' + h + ' px';
      document.getElementById('dpr').textContent = dpr.toFixed(1) + 'x';
      document.getElementById('vpBadge').textContent = w + ' × ' + h + ' CSS';

      const mb = document.getElementById('modeBadge');
      if (w <= 540) {
        mb.textContent = 'MOBILE LAYOUT';
        mb.className = 'badge mobile';
      } else if (w <= 780) {
        mb.textContent = 'TABLET / SPLIT LAYOUT';
        mb.className = 'badge tablet';
      } else {
        mb.textContent = 'DESKTOP LAYOUT';
        mb.className = 'badge';
      }
    }
    tick();
    setInterval(tick, 500);
    window.addEventListener('resize', tick);
  </script>
</body>
</html>
"""

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = HTML.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_HEAD(self):
        body = HTML.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()

    def log_message(self, fmt, *args):
        pass

if __name__ == "__main__":
    class ReusableThreadingHTTPServer(http.server.ThreadingHTTPServer):
        allow_reuse_address = True

    with ReusableThreadingHTTPServer(("127.0.0.1", PORT), Handler) as httpd:
        print(f"Demo server listening on http://127.0.0.1:{PORT}", flush=True)
        httpd.serve_forever()
