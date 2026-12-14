(() => {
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
})()