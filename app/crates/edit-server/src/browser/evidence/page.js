(async () => {
      const phrase = "@@PHRASE@@"; const selector = "@@SELECTOR@@";
      // Chrome's own error page (the site refused or dropped the connection) is never the source.
      if (location.protocol === 'chrome-error:') return {error: 'The page did not load (the site refused the connection): try again in a few minutes'};
      for (let waited = 0; document.readyState === 'loading' && waited < 10000; waited += 500) await new Promise(resolve => setTimeout(resolve, 500));
      let element = null;
      for(let attempt=0;attempt<10;attempt++) {
        element = selector ? document.querySelector(selector) : null;
        if (!element && phrase) {
        const needle = phrase.toLowerCase().replace(/\s+/g, ' ').trim();
        element = [...document.querySelectorAll('p, h1, h2, h3, blockquote, article, [data-testid="tweetText"], ytd-rich-item-renderer')]
          .filter(e => e.textContent.toLowerCase().replace(/\s+/g, ' ').includes(needle))
          .sort((a,b) => a.textContent.length-b.textContent.length)[0];
        }
        if (element || (!phrase && !selector)) break;
        await new Promise(resolve=>setTimeout(resolve,750));
      }
      if ((phrase || selector) && !element) return {error: 'The requested text/element is not on the loaded page; do not fabricate it.'};
      if (element) {
        element.scrollIntoView({block:'center',behavior:'instant'});
        // A wall that comes in as the page is scrolled (LAist's, Nov 8) is taken off too, and the place measured after.
        await new Promise(resolve=>setTimeout(resolve,1500));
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
})();
        await new Promise(resolve=>setTimeout(resolve,300));
        element.scrollIntoView({block:'center',behavior:'instant'});
      }
      const body = document.body.innerText;
      // A page that drew nothing (an archived page the Wayback Machine served too slowly or refused, Nov 8):
      // no words but the archive's own bar, no picture or video of any size. Said, never captured as a white card.
      const own = (() => {
  if ([...document.querySelectorAll('img, video, canvas, svg')].some(e => { const b = e.getBoundingClientRect(); return b.width > 200 && b.height > 150 && !e.closest('[id^="wm-"]'); })) return 'picture'.repeat(4);
  let own = '';
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node && own.length < 40; node = walker.nextNode()) {
    const parent = node.parentElement;
    if (!parent || !node.textContent.trim() || parent.closest('script, style, noscript, [id^="wm-"]')) continue;
    const range = document.createRange(); range.selectNodeContents(node);
    const box = range.getBoundingClientRect();
    if (box.width > 0 && box.height > 0 && getComputedStyle(parent).visibility !== 'hidden') own += node.textContent.trim() + ' ';
  }
  return own.trim();
})();
      if (own.length < 20) return {error: 'The page drew nothing to capture' + (location.hostname === 'web.archive.org' ? ' (the Wayback Machine is slow or refusing just now): try again in a few minutes, or use a screenshot of it the script gives' : '')};
      if (/^(Just a moment|Access denied|Sign in to X|Sign in to confirm)/i.test(body.trim())) return {error:'The site showed a login or bot check'};
      // A parked domain's page ("Related Searches" and stock pictures: ModelingWorks.com's 2013 capture, Nov 9) is never the site.
      if (/related searches|(domain|this site) (is|may be) for sale|buy this domain|domain (is )?parked|parked free/i.test(body)) return {error: 'The page is a parked domain' + (location.hostname === 'web.archive.org' ? ' (captured ' + (location.pathname.split('/')[2] || '') + '), not the site: the archive holds no capture of the site itself then; give a date the site was up (web/<year>/…), or say it cannot be had' : ', not the site')};
      const r = element?.getBoundingClientRect();
      // The phrase's own lines, in the page's pixels: its words' range in the element, one box per line.
      const lines = [];
      if (element && phrase) {
        const needle = phrase.toLowerCase().replace(/\s+/g, ' ').trim();
        const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT); const map = []; let flat = '';
        for (let node = walker.nextNode(); node; node = walker.nextNode()) {
          const said = node.textContent.toLowerCase();
          for (let i = 0; i < said.length; i++) {
            const space = /\s/.test(said[i]);
            if (space && (flat.endsWith(' ') || flat === '')) continue;
            flat += space ? ' ' : said[i]; map.push([node, i]);
          }
        }
        const at = flat.indexOf(needle);
        if (at >= 0) {
          const range = document.createRange();
          range.setStart(map[at][0], map[at][1]); const last = map[at + needle.length - 1]; range.setEnd(last[0], last[1] + 1);
          for (const box of range.getClientRects()) {
            if (box.width < 2 || box.height < 2) continue;
            const same = lines.find((line) => Math.abs(line.y - (box.y + scrollY)) < box.height * 0.5);
            if (same) { const right = Math.max(same.x + same.width, box.x + scrollX + box.width); same.x = Math.min(same.x, box.x + scrollX); same.width = right - same.x; same.height = Math.max(same.height, box.height); }
            else lines.push({ x: box.x + scrollX, y: box.y + scrollY, width: box.width, height: box.height });
          }
        }
      }
      const column = r ? { left: r.x + scrollX, right: r.x + scrollX + r.width } : null;
      const pageHeight = Math.max(document.documentElement.scrollHeight, innerHeight);
      // The crop in the page's own coordinates (what captureScreenshot's clip takes): the element's place in the
      // window plus how far the page is scrolled. Without the scroll, a phrase scrolled to the middle of a long
      // article was cropped from a part of the page never drawn: a white picture (LAist, Nov 8).
      return {lines,column,pageHeight,title:document.title,url:location.href,selection:element?.innerText?.slice(0,500),rect:r?{x:Math.max(0,r.x-12)+scrollX,y:Math.max(0,r.y-12)+scrollY,width:Math.min(innerWidth-Math.max(0,r.x-12),r.width+24),height:Math.min(innerHeight-Math.max(0,r.y-12),r.height+24)}:null};
    })()