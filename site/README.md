# The website

<https://hardbyte.github.io/hitari/> shows what Hītari does, and has a guide to OpenTelemetry for Rust. It is
plain HTML, CSS and JavaScript with no build step.

    python3 -m http.server -d site

- **`index.html` has the text,** `site.js` the scenes, and `art.js` what they are drawn with.
- **The colours are at the top of `site.css`.** The scenes read them from there. Orange marks only what
  went wrong, or the one request or customer being followed.
- **The stones on the sieve aren't staged.** `sifter` in `art.js` lets each one fall or stay by its size.
- **On a new release of OpenTelemetry for Rust,** check the code, the table of versions and the default
  histogram buckets again. The page names the month when that was last done.

A change to this directory on `main` goes out by itself, through `.github/workflows/site.yml`.

The fonts, [Anton](fonts/anton-LICENSE.txt) and [Martian Mono](fonts/martian-mono-LICENSE.txt), are under the
SIL Open Font License.
