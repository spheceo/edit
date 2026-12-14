(() => {
  const walls = /log in|sign up|see photos|see more from|continue with|sign in|accept all|allow all|cookies|create new account/i;
  const area = innerWidth * innerHeight;
  const covering = (el) => { const r = el.getBoundingClientRect(); return r.width * r.height > area * 0.15; };
  let removed = 0;
  // A wall drawn in a shadow root over the article (LAist's "Want to read more? … log in", Nov 8): its words are
  // in the shadow, never in the page's innerText. A shadow of a few words of sign-in is a gate, never the page.
  for (const el of [...document.querySelectorAll('body *')]) {
    if (!el.shadowRoot) continue;
    // Its words, not its stylesheet (LAist's shadow is 6,000 characters of CSS around a few lines).
    const said = [...el.shadowRoot.querySelectorAll('style, script')].reduce((text, sheet) => text.replace(sheet.textContent || '', ''), el.shadowRoot.textContent || '');
    // Wherever its host sits: in the article on Nov 9, a 0-pixel static host (allegro-content-gate) whose form drew over it.
    if (walls.test(said) && said.trim().length < 2000) { el.remove(); removed++; }
  }
  for (const el of [...document.querySelectorAll('[role="dialog"], [aria-modal="true"]')]) {
    const said = el.innerText || '';
    if (!walls.test(said) || said.length > 400) continue;
    let top = el;
    while (top.parentElement && top.parentElement !== document.body && getComputedStyle(top.parentElement).position === 'fixed') top = top.parentElement;
    top.remove(); removed++;
  }
  for (const el of [...document.querySelectorAll('body *')]) {
    const style = getComputedStyle(el);
    if (style.position !== 'fixed' && style.position !== 'sticky') continue;
    const text = el.innerText || '';
    const r = el.getBoundingClientRect();
    // The page itself pinned in place while a wall is up (Instagram's profile, its top bar saying "Log In"): let go, never removed.
    if (text.length > 400) { el.style.setProperty('position', 'relative', 'important'); continue; }
    // A wall (a few words), or the dimmed backdrop behind one (most of the screen, next to no words of its own).
    if ((covering(el) && walls.test(text)) || (r.width * r.height > area * 0.6 && text.trim().length < 40)) { el.remove(); removed++; }
  }
  // What a gate leaves on the words under it once it's gone (LAist blurs the article): no blur, no fade.
  if (removed > 0) for (const el of [...document.querySelectorAll('body *')]) {
    const style = getComputedStyle(el);
    if (/blur/.test(style.filter)) el.style.setProperty('filter', 'none', 'important');
    if (style.maskImage && style.maskImage !== 'none') el.style.setProperty('mask-image', 'none', 'important');
    if (style.webkitMaskImage && style.webkitMaskImage !== 'none') el.style.setProperty('-webkit-mask-image', 'none', 'important');
  }
  for (const el of [document.documentElement, document.body]) { el.style.setProperty('overflow', 'auto', 'important'); el.style.setProperty('position', 'static', 'important'); }
  return removed;
})()