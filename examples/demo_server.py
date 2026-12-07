#!/usr/bin/env python3
"""Simple interactive demo webserver for testing terminal-app in Chrome inside Rex."""
import http.server
import socketserver
import sys

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8787

HTML = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>terminal-app · Headless Chrome in Rex</title>
  <style>
    :root { --bg: #0f1117; --card: #181c26; --fg: #e6edf3; --muted: #8b949e; --accent: #58a6ff; }
    * { box-sizing: border-box; }
    body {
      margin: 0; padding: 28px; font-family: system-ui, -apple-system, sans-serif;
      background: var(--bg); color: var(--fg); line-height: 1.5;
    }
    .wrap { max-width: 720px; margin: 0 auto; }
    .badge {
      display: inline-block; padding: 4px 10px; border-radius: 999px;
      background: #1f6feb33; color: #79c0ff; font-size: 12px; font-weight: 600;
      letter-spacing: 0.04em; text-transform: uppercase;
    }
    h1 { margin: 12px 0 6px; font-size: 28px; }
    p.sub { margin: 0 0 22px; color: var(--muted); }
    .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(220px, 1fr)); gap: 14px; }
    .card {
      background: var(--card); border: 1px solid #2b3242; border-radius: 12px; padding: 16px;
    }
    .card h2 { margin: 0 0 8px; font-size: 15px; color: #c9d1d9; }
    button {
      background: var(--accent); color: #0b1018; border: 0; border-radius: 8px;
      padding: 9px 14px; font-weight: 600; font-size: 14px; cursor: pointer;
    }
    button:hover { filter: brightness(1.1); }
    input[type="text"] {
      width: 100%; padding: 9px 12px; border-radius: 8px; border: 1px solid #30363d;
      background: #0d1117; color: var(--fg); font-size: 14px;
    }
    .metric { font-size: 26px; font-weight: 700; color: #7ee787; font-variant-numeric: tabular-nums; }
    .hint { margin-top: 18px; font-size: 13px; color: var(--muted); }
    code { background: #21262d; padding: 2px 6px; border-radius: 5px; color: #f0f6fc; }
  </style>
</head>
<body>
  <div class="wrap">
    <span class="badge">Headless Linux Xvfb · Kitty Graphics · Rex</span>
    <h1>terminal-app is live!</h1>
    <p class="sub">This Chrome window is running headlessly on Linux and streaming live into your Rex pane.</p>

    <div class="grid">
      <div class="card">
        <h2>Click Test</h2>
        <div class="metric" id="count">0 clicks</div>
        <div style="margin-top: 10px;">
          <button id="btn" onclick="bump()">Click me</button>
        </div>
      </div>

      <div class="card">
        <h2>Keyboard Test</h2>
        <input id="box" type="text" placeholder="Type here inside Rex..." oninput="mirror(this.value)" />
        <div id="echo" style="margin-top: 8px; font-size: 13px; color: #79c0ff;">Ready for input</div>
      </div>

      <div class="card">
        <h2>Live Clock & Viewport</h2>
        <div class="metric" id="clock">--:--:--</div>
        <div id="vp" style="margin-top: 8px; font-size: 13px; color: #8b949e;"></div>
      </div>
    </div>

    <p class="hint">
      Try clicking, typing, scrolling, or resizing this Rex pane. Press <code>Ctrl+Q</code> to close.
    </p>
  </div>

  <script>
    let clicks = 0;
    function bump() {
      clicks++;
      document.getElementById('count').textContent = clicks + (clicks === 1 ? ' click' : ' clicks');
    }
    function mirror(v) {
      document.getElementById('echo').textContent = v ? 'Typed: ' + v : 'Ready for input';
    }
    function tick() {
      document.getElementById('clock').textContent = new Date().toLocaleTimeString();
      document.getElementById('vp').textContent = window.innerWidth + ' × ' + window.innerHeight + ' px';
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

    def log_message(self, fmt, *args):
        pass

if __name__ == "__main__":
    class ReusableThreadingHTTPServer(http.server.ThreadingHTTPServer):
        allow_reuse_address = True

    with ReusableThreadingHTTPServer(("127.0.0.1", PORT), Handler) as httpd:
        print(f"Demo server listening on http://127.0.0.1:{PORT}", flush=True)
        httpd.serve_forever()
