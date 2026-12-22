// Apply the theme before anything shows, to prevent a flash. Not inline: the
// server that serves this page to browsers forbids inline scripts.
(function () {
  const stored = localStorage.getItem('theme');
  const prefersDark = window.matchMedia('(prefers-color-scheme: dark)').matches;
  if (stored === 'dark' || (stored !== 'light' && prefersDark)) document.documentElement.classList.add('dark');
})();
