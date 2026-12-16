/* Forgeframe project site — small enhancements only. */
(function () {
  'use strict';

  var root = document.documentElement;
  var reduceMotion = window.matchMedia('(prefers-reduced-motion: reduce)');

  /* Theme toggle: follows the system theme until the visitor chooses one. */
  var toggle = document.querySelector('[data-theme-toggle]');

  function currentTheme() {
    if (root.dataset.theme === 'light' || root.dataset.theme === 'dark') {
      return root.dataset.theme;
    }
    return window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
  }

  function updateToggle() {
    if (!toggle) return;
    var next = currentTheme() === 'dark' ? 'light' : 'dark';
    var label = 'Switch to ' + next + ' theme';
    toggle.setAttribute('aria-label', label);
    toggle.setAttribute('title', label);
  }

  if (toggle) {
    toggle.hidden = false;
    updateToggle();
    toggle.addEventListener('click', function () {
      var next = currentTheme() === 'dark' ? 'light' : 'dark';
      root.dataset.theme = next;
      try {
        localStorage.setItem('forgeframe-theme', next);
      } catch (e) {}
      updateToggle();
    });

    var scheme = window.matchMedia('(prefers-color-scheme: light)');
    if (scheme.addEventListener) scheme.addEventListener('change', updateToggle);
    else if (scheme.addListener) scheme.addListener(updateToggle);
  }

  /* Roadmap: the line draws as the visitor scrolls through the milestones. */
  var timeline = document.querySelector('[data-roadmap]');
  if (!timeline) return;

  var legs = Array.prototype.slice.call(timeline.querySelectorAll('.milestone__leg-progress'));
  var items = Array.prototype.slice.call(timeline.querySelectorAll('.milestone'));
  var ticking = false;
  var activeIndex = -1;

  function clamp(value, min, max) {
    return Math.min(max, Math.max(min, value));
  }

  function easeOutCubic(t) {
    return 1 - Math.pow(1 - t, 3);
  }

  function setActive(index) {
    if (index === activeIndex) return;
    activeIndex = index;
    items.forEach(function (item, i) {
      item.classList.toggle('is-active', i === index);
    });
  }

  function showFinal() {
    legs.forEach(function (leg) {
      leg.style.strokeDashoffset = '0';
    });
    setActive(-1);
  }

  function render() {
    ticking = false;
    if (reduceMotion.matches) {
      showFinal();
      return;
    }

    var rect = timeline.getBoundingClientRect();
    var vh = window.innerHeight || document.documentElement.clientHeight;
    var readingLine = vh * 0.55;
    var progress = clamp((readingLine - rect.top) / Math.max(1, rect.height), 0, 1);
    var head = progress * legs.length;

    legs.forEach(function (leg, i) {
      var k = easeOutCubic(clamp(head - i, 0, 1));
      leg.style.strokeDashoffset = String(1 - k);
    });

    var active = Math.min(items.length - 1, Math.floor(head + 0.0001));
    setActive(active);
  }

  function requestRender() {
    if (ticking) return;
    ticking = true;
    window.requestAnimationFrame(render);
  }

  function onMotionChange() {
    if (reduceMotion.matches) showFinal();
    else requestRender();
  }

  if (reduceMotion.matches) showFinal();
  else render();

  window.addEventListener('scroll', requestRender, { passive: true });
  window.addEventListener('resize', requestRender, { passive: true });

  if (reduceMotion.addEventListener) reduceMotion.addEventListener('change', onMotionChange);
  else if (reduceMotion.addListener) reduceMotion.addListener(onMotionChange);
})();
