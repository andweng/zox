// Clips play on their own, except for visitors who ask for less motion: theirs show the still
// poster until they press play. The pages leave `autoplay` out, so no clip starts before this runs
// or without JavaScript. document$ fires on every page load, instant navigation included.
document$.subscribe(() => {
  if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  for (const video of document.querySelectorAll("figure.clip video")) {
    video.play().catch(() => {}); // a browser that refuses autoplay keeps the poster
  }
});
