// Applies the saved theme before the first paint, so a dark page does not open
// white. A file of its own because the page's CSP allows no inline script.
// Keep the key and the default in step with `readTheme` in src/settings.tsx.
(function () {
  var theme = 'light';
  try {
    var saved = localStorage.getItem('atomcode.theme');
    if (saved === 'light' || saved === 'dark' || saved === 'system') theme = saved;
  } catch (e) { /* storage refused: the default */ }
  document.documentElement.setAttribute('data-theme', theme);
})();
