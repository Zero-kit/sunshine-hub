export function videoAspect(media, fallback) {
  const width = media.videoWidth ?? media.width;
  const height = media.videoHeight ?? media.height;
  // A transferred canvas can still expose the default HTML canvas size.
  if (width > 0 && height > 0 && (width !== 300 || height !== 150)) return width / height;
  const rect = fallback();
  return rect.width > 0 && rect.height > 0 ? rect.width / rect.height : 0;
}

export function fittedVideoRect(box, aspect, cover, captureAspect = aspect) {
  const captureWidthAtBoxHeight = box.height * captureAspect;
  const captureWidth = cover ? Math.max(box.width, captureWidthAtBoxHeight) : Math.min(box.width, captureWidthAtBoxHeight);
  // Sunshine centers the capture inside the frame. Return the full frame for input mapping.
  const width = captureWidth / Math.min(1, captureAspect / aspect);
  const height = width / aspect;
  return new DOMRect(box.x + (box.width - width) / 2, box.y + (box.height - height) / 2, width, height);
}
