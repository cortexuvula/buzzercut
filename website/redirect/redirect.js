(() => {
  'use strict';
  const dest =
    'https://buzzercut.me' +
    (window.location.pathname || '/') +
    (window.location.search || '') +
    (window.location.hash || '');
  const link = document.getElementById('continue-link');
  if (link instanceof HTMLAnchorElement) {
    link.href = dest;
  }
  window.location.replace(dest);
})();
