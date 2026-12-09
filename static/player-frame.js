export function videoAspect(media, fallback) {
  const width = media.videoWidth ?? media.width;
  const height = media.videoHeight ?? media.height;
  // A transferred canvas can still expose the default HTML canvas size.
  if (width > 0 && height > 0 && (width !== 300 || height !== 150)) return width / height;
  const rect = fallback();
  return rect.width > 0 && rect.height > 0 ? rect.width / rect.height : 0;
}

export function fittedVideoRect(box, aspect, cover) {
  const widthAtBoxHeight = box.height * aspect;
  const useBoxWidth = cover ? widthAtBoxHeight < box.width : widthAtBoxHeight > box.width;
  const width = useBoxWidth ? box.width : widthAtBoxHeight;
  const height = useBoxWidth ? box.width / aspect : box.height;
  return new DOMRect(box.x + (box.width - width) / 2, box.y + (box.height - height) / 2, width, height);
}
