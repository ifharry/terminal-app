#!/usr/bin/env python3
"""Responsive 60-120fps smooth-scroll interactive demo webserver for terminal-app in Rex."""
import http.server
import sys

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8787

HTML = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>terminal-app · 60–120fps Responsive Chrome in Rex</title>
  <style>
    :root {
      --bg: #0d1117; --card: #161b22; --border: #30363d;
      --fg: #e6edf3; --muted: #8b949e; --accent: #58a6ff; --green: #3fb950;
    }
    * { box-sizing: border-box; }
    html { scroll-behavior: smooth; }
    body {
      margin: 0; padding: 0; font-family: system-ui, -apple-system, sans-serif;
      background: var(--bg); color: var(--fg); line-height: 1.45;
    }
    .sticky-hud {
      position: sticky; top: 0; z-index: 10;
      display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px;
      padding: 10px 16px; background: rgba(13, 17, 23, 0.88);
      backdrop-filter: blur(10px); border-bottom: 1px solid var(--border);
    }
    .badges { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; }
    .badge {
      display: inline-block; padding: 4px 10px; border-radius: 999px;
      background: #1f6feb33; color: #79c0ff; font-size: 11px; font-weight: 700;
      letter-spacing: 0.04em; text-transform: uppercase; font-variant-numeric: tabular-nums;
    }
    .badge.mobile { background: #23863633; color: #7ee787; }
    .badge.tablet { background: #d2992233; color: #f2cc60; }
    .badge.fps { background: #8957e533; color: #d2a8ff; }
    .wrap { max-width: 840px; margin: 0 auto; padding: 18px 16px 64px; }
    h1 { margin: 4px 0 6px; font-size: 26px; }
    p.sub { margin: 0 0 18px; color: var(--muted); font-size: 15px; }
    .grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 14px; margin-bottom: 24px; }
    .card {
      background: var(--card); border: 1px solid var(--border);
      border-radius: 14px; padding: 16px;
    }
    .card h2 { margin: 0 0 8px; font-size: 13px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.05em; }
    button {
      width: 100%; background: var(--accent); color: #0b1018; border: 0; border-radius: 10px;
      padding: 11px 16px; font-weight: 700; font-size: 15px; cursor: pointer;
    }
    button:active { transform: scale(0.98); }
    input[type="text"] {
      width: 100%; padding: 10px 12px; border-radius: 10px; border: 1px solid var(--border);
      background: #0d1117; color: var(--fg); font-size: 15px;
    }
    .metric { font-size: 26px; font-weight: 800; color: var(--green); font-variant-numeric: tabular-nums; }
    .kv { font-size: 13px; color: var(--muted); margin-top: 4px; }
    .kv strong { color: var(--fg); }
    .spinner-row {
      display: flex; align-items: center; gap: 12px; margin: 0 0 18px;
      padding: 12px 14px; border-radius: 12px; background: var(--card); border: 1px solid var(--border);
    }
    .bar-track {
      flex: 1; height: 10px; border-radius: 999px; background: #21262d; overflow: hidden; position: relative;
    }
    .bar-dot {
      position: absolute; top: 0; left: 0; width: 22%; height: 100%; border-radius: 999px;
      background: linear-gradient(90deg, #58a6ff, #3fb950); will-change: transform;
    }
    .feed-title { margin: 0 0 12px; font-size: 15px; color: var(--muted); }
    .feed { display: grid; grid-template-columns: repeat(2, 1fr); gap: 12px; }
    .feed-card {
      padding: 14px 16px; border-radius: 12px; border: 1px solid var(--border);
      background: linear-gradient(135deg, #161b22 0%, #1c2330 100%);
    }
    .feed-card .num { font-size: 12px; font-weight: 700; opacity: 0.8; }
    .feed-card h3 { margin: 4px 0 6px; font-size: 16px; }
    .feed-card p { margin: 0; font-size: 13px; color: var(--muted); }
    code { background: #21262d; padding: 2px 6px; border-radius: 5px; color: #f0f6fc; }

    @media (max-width: 780px) {
      .grid { grid-template-columns: repeat(2, 1fr); }
    }
    @media (max-width: 540px) {
      .wrap { padding: 14px 12px 48px; }
      h1 { font-size: 22px; }
      .grid { grid-template-columns: 1fr; gap: 10px; }
      .feed { grid-template-columns: 1fr; gap: 10px; }
    }
  </style>
</head>
<body>
  <div class="sticky-hud">
    <div class="badges">
      <span class="badge" id="modeBadge">DETECTING...</span>
      <span class="badge" id="vpBadge">-- × --</span>
      <span class="badge fps" id="fpsBadge">-- FPS</span>
    </div>
    <span class="badge" id="scrollBadge">y=0</span>
  </div>

  <div class="wrap">
    <h1>terminal-app · 60–120fps</h1>
    <p class="sub">Hardware SIMD + async FramePump + smooth scrolling, live inside your Rex pane.</p>

    <div class="spinner-row">
      <span style="font-size:12px;color:#8b949e;white-space:nowrap;">Live Motion</span>
      <div class="bar-track"><div class="bar-dot" id="motionDot"></div></div>
    </div>

    <div class="grid">
      <div class="card">
        <h2>Tap / Click Test</h2>
        <div class="metric" id="count">0 taps</div>
        <div style="margin-top: 10px;">
          <button id="btn" onclick="bump()">Tap / Click me</button>
        </div>
      </div>

      <div class="card">
        <h2>Keyboard Test</h2>
        <input id="box" type="text" placeholder="Type inside Rex..." oninput="mirror(this.value)" />
        <div id="echo" style="margin-top: 8px; font-size: 13px; color: #79c0ff;">Ready for input</div>
      </div>

      <div class="card">
        <h2>Viewport &amp; DPR</h2>
        <div class="metric" id="clock">--:--:--</div>
        <div class="kv">CSS: <strong id="cssVp">--</strong> · DPR: <strong id="dpr">--</strong></div>
      </div>
    </div>

    <p class="feed-title">Smooth Scroll Stress Feed (40 cards — scroll fast up &amp; down!)</p>
    <div class="feed" id="feed"></div>
  </div>

  <script>
    const hues = [210, 150, 270, 35, 330, 185];
    const feed = document.getElementById('feed');
    for (let i = 1; i <= 40; i++) {
      const h = hues[i % hues.length];
      const el = document.createElement('div');
      el.className = 'feed-card';
      el.style.borderLeft = `4px solid hsl(${h}, 80%, 60%)`;
      el.innerHTML = `<div class="num" style="color:hsl(${h},85%,70%)">CARD #${String(i).padStart(2,'0')}</div>
        <h3>Smooth Scroll Benchmark Card ${i}</h3>
        <p>Swipe or wheel-scroll rapidly to test 60–120fps Kitty graphics strip &amp; SIMD diffing inside Rex.</p>`;
      feed.appendChild(el);
    }

    let clicks = 0;
    function bump() {
      clicks++;
      document.getElementById('count').textContent = clicks + (clicks === 1 ? ' tap' : ' taps');
    }
    function mirror(v) {
      document.getElementById('echo').textContent = v ? 'Typed: ' + v : 'Ready for input';
    }

    function updateVp() {
      const w = window.innerWidth, h = window.innerHeight, dpr = window.devicePixelRatio || 1;
      document.getElementById('cssVp').textContent = w + '×' + h;
      document.getElementById('dpr').textContent = dpr.toFixed(1) + 'x';
      document.getElementById('vpBadge').textContent = w + '×' + h + ' CSS';
      const mb = document.getElementById('modeBadge');
      if (w <= 540) { mb.textContent = 'MOBILE'; mb.className = 'badge mobile'; }
      else if (w <= 780) { mb.textContent = 'SPLIT / TABLET'; mb.className = 'badge tablet'; }
      else { mb.textContent = 'DESKTOP'; mb.className = 'badge'; }
    }
    updateVp();
    window.addEventListener('resize', updateVp);
    window.addEventListener('scroll', () => {
      document.getElementById('scrollBadge').textContent = 'y=' + Math.round(window.scrollY);
    }, { passive: true });

    let frames = 0, fpsT0 = performance.now();
    const dot = document.getElementById('motionDot');
    const fpsEl = document.getElementById('fpsBadge');
    function anim(t) {
      frames++;
      const pos = (Math.sin(t / 500) * 0.5 + 0.5) * 355;
      dot.style.transform = `translateX(${pos.toFixed(1)}%)`;
      const dt = t - fpsT0;
      if (dt >= 500) {
        fpsEl.textContent = (frames * 1000 / dt).toFixed(0) + ' FPS';
        frames = 0;
        fpsT0 = t;
      }
      requestAnimationFrame(anim);
    }
    requestAnimationFrame(anim);

    setInterval(() => {
      document.getElementById('clock').textContent = new Date().toLocaleTimeString();
    }, 500);
    document.getElementById('clock').textContent = new Date().toLocaleTimeString();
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
