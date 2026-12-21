// Sets the colour scheme before the first paint (no flash of another one).
// A plain script, loaded in <head> before the stylesheet; app.js has the
// switch. Schemes: fancy (default), bright, dark.
(function () {
  var t = null;
  try { t = localStorage.getItem('rr-theme'); } catch (e) { /* storage disabled */ }
  if (t !== 'bright' && t !== 'dark') t = 'fancy';
  document.documentElement.setAttribute('data-theme', t);
})();
