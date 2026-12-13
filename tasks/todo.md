# Current priorities (lead queue)

Ordered; the lead works through these serially (one local build queue). Details per item in the
linked task files; everything else is in backlog.md. The v0 engine notes are in history-v0.md.

1. [ ] Preview: build merged master (SpiderMonkey + DPI + animations), gates, swap the user's preview.
2. [ ] Video flashing and video painted above later content -- media.md (agent/media wip).
3. [ ] Stacking/z-index (fixed header vs transformed content), Google box-shadows -- agent/layout wip.
4. [ ] Clicks: Wikipedia/YouTube/GitHub menus and sidebars, label/details/dialog -- agent/clicks wip.
5. [ ] DuckDuckGo: window.parent, webpack chunk loading -- agent/webstd wip.
6. [ ] SpiderMonkey memory per tab on real sessions (1 GB for 5 tabs reported) -- js-engine.md.
7. [ ] YouTube: feed, watch memory blow-up, player POST body, BotGuard environment -- web-components.md, js-engine.md.
8. [ ] Rendering performance: scroll, effects caching -- agent/renderperf wip.
9. [ ] Browser UI polish + diagnostics/console panel -- agent/chromeui wip.
10. [ ] Iframes with scripts -- agent/iframes wip.
11. [ ] Network first-load: streamed HTML, priorities, preconnect, bfcache -- agent/networking wip.
12. [ ] Process per tab: GPU raster in broker, then default on -- process-model.md.
13. [ ] Multitasking: lifecycle states, warm hibernation -- multitasking.md.
14. [ ] Code health: split engine.rs (>1150 lines), CI on GitHub Actions.
