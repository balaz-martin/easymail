# 0010 — Experimental HTML view (exception to §9.2)

* Status: accepted by the project owner, 2026-11-23 ("varianta B"), as a
  recorded **exception** to the specification
* Specification: §9.2 ("HTML is disabled in 1.0 or available only as an
  experimental feature after a security audit"), §28 ("HTML: Disabled until
  approved by audit")

## Decision

An **experimental, opt-in** HTML view of messages in the reading window, so
that screen-reader users can move through the text and its links in browse
mode. It is **off by default**; switching it on (Zobrazit, Zobrazovat zprávy
v HTML, or Nastavení, Soukromí a zabezpečení) needs an explicit confirmation
that says it has not had an independent security audit. The message list
preview stays plain text; Ctrl+Shift+H switches the reading window between
HTML and plain text.

## Protection (three independent walls)

1. **Allowlist sanitizer** in the core (`mime::sanitize_html`, crate
   `ammonia` on html5ever): only text-structure elements; attributes per
   element (`a href`, `img alt`, table spans); URLs only `http`, `https`,
   `mailto`; `rel="noopener noreferrer nofollow"`; scripts, styles, forms,
   frames, objects, SVG/MathML, comments, `style` attributes and every image
   address removed (a remote image leaves "[Vzdálený obrázek zablokován]" and
   its description). The previous hand-written denylist sanitizer was
   replaced; a test covers 20 known attack forms.
2. **Content-Security-Policy** of the page (`mime::safe_html_document`):
   `default-src 'none'; style-src 'unsafe-inline'; img-src 'none';
   form-action 'none'; base-uri 'none'` — no script runs and nothing loads,
   even if something got past the sanitizer.
3. **Navigation guard** (`ui/html_view.py`): the embedded browser (Edge
   WebView2; WebKitGTK on Linux) may show only that page. Every navigation and
   new window is vetoed; an activated link goes through the same check as the
   link list (`open_link_safely`: http(s)/mailto only, suspicious links warn)
   and opens in the system browser. No context menu, developer tools or history.

Keys: the embedded browser keeps the keys while focus is in the page, so the
application injects its own small key script (the page's scripts stay blocked;
a host script is not subject to the page's CSP). It forwards only Escape and
the reading window's shortcuts from the Action Registry through a script
message channel; every other key (copying, moving) stays with the page.

Verified with the real WebView2: an inline script in the page did not run,
the text rendered, a link click was vetoed and handed to the check, the page
stayed; Escape, Ctrl+Shift+H and Alt+2 reached the window, Ctrl+C did not.

## Not done / risks

* No independent security audit (the owner accepted this for the
  experimental feature). Before 1.0 is released with this feature, an audit
  or the decision to keep it off by default is due.
* The embedded browser itself (WebView2 / WebKitGTK) is a large attack
  surface; it is kept current by the operating system, not by EasyMail.
* Linux: WebKitGTK not built or tested.
