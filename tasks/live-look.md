# live look: real sites beside Edge

`node scripts/gate/look.mjs <browser.exe> <out-dir> <url>...` opens each site in sarko and in Edge,
writes `<n>.png` (sarko left), and lists controls that are covered only in sarko and script errors.
A listed control is a lead, not a proven bug: sites serve different pages to each browser.

## Fixed (2027-01-01)

| Site | Cause | Where |
|---|---|---|
| many (CSS-in-JS) | a `<style>` inserted before older ones won the cascade | `sarko_sheet_order`, blitz-dom `document.rs` |
| Microsoft sign-in | a rule added during a fade from `opacity: 0` left it at 0: the missing keyframe read the animated value | stylo `matching.rs`, `rule_tree/mod.rs` `remove_animated_values` |
| Instagram | contents had no boxes after `content-visibility: hidden` was dropped | blitz-dom `damage.rs`, `resolve.rs` |
| Discord login | paint order | compositor.md |

| Airbnb, any AVIF site | AVIF/HEIF/JPEG XL never decoded in tab processes: COM does not load in the sandbox. The broker decodes (`media/proxy.rs` ops 234, 235) | `imagecodec.rs` |
| AVIF with transparency | WIC drops the alpha image; it is decoded as a second primary image | `imagecodec.rs` `alpha_as_primary` |
| Notion | `@scope` was switched off | blitz-dom `stylo/prefs.rs` |

WPT then found four regressions in these fixes, all fixed: a `<link>` removed while loading styled the
page (and crashed the new order), `new CSSStyleSheet({disabled})` was ignored, `contain: layout`
made no stacking context, `composite: add` animations did not build on each other.

`remove_animated_values` must keep the SMIL level: Web Animations live there (`--anim` catches it).
Each has a check in `tests/js.html`. Panes, old and new build alternated 3 times, medians: idle
310 and 262 ms/s, load 309 and 294 ms; within the noise.

## Open

- CSS features Edge has and sarko lacks (CSS.supports on both): `filter: url()`, painting `::first-line`, `text-emphasis`, scroll-driven animations, `field-sizing`,
  `scrollbar-gutter`, `-webkit-text-stroke`, and media features such as `(display-mode)`.
- `aspect-ratio`: text, flex and grid items with visible overflow shrink below the width Edge keeps.
- A page wider than the window: an image or gradient page background is painted on the root
  box only, so it ends at the first window width (solid colours cover all).
- Each animated frame still records the page again to move one layer (about 0.5 ms on Wikipedia).
- Notion: `Function.prototype.call
  called on incompatible undefined`.
- Airbnb: hearts drawn solid black.
- Pinterest: "Continue with Google" frame is cut off and its text is off centre.
- Twitch: the live player stays black, controls show play. importScripts NetworkError (Dropbox too).
- Discord: no QR code ("Could not complete Remote Auth login"), slow to first form.
- Instagram: gradient text (`background-clip: text` on an inline span) not drawn.
- Booking: button and heading weight lighter than Edge.
- Bing: a blob module fails to load; the temperature chart is black.
- Netflix: font of the language menu, `gtag is not defined`.
- Spotify: cards wider than in Edge.
- File inputs: their internal button and label are visible to `querySelectorAll` (built in
  vendor/blitz-dom/src/mutator.rs, needs hidden children).
- Dead host names take 1-3 s to fail the first time. That is Windows' own lookup (Node is the same),
  not sarko. Refused loopback ports take 2 s (Node: 3 ms, it turns SYN retries off).
