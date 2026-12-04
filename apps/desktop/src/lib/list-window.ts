/**
 * Dependency-free virtual windowing math for large scrollable lists.
 *
 * Uses top/bottom spacer heights so visible rows render in normal document flow
 * with zero CSS/layout breakage while capping mounted DOM nodes to the viewport
 * plus overscan.
 */

export interface VisibleWindowParams {
  totalCount: number;
  scrollTop: number;
  viewportHeight: number;
  itemHeight: number;
  overscan?: number;
  fallbackCount?: number;
}

export interface VisibleWindow {
  /** Inclusive index of the first item to render. */
  startIndex: number;
  /** Exclusive index past the last item to render (suitable for `.slice(startIndex, endIndex)`). */
  endIndex: number;
  /** Pixel height for the top spacer element above the rendered slice. */
  topSpacerHeight: number;
  /** Pixel height for the bottom spacer element below the rendered slice. */
  bottomSpacerHeight: number;
  /** Total estimated content height in pixels (`totalCount * itemHeight`). */
  totalHeight: number;
}

export interface ScrollIntoViewParams {
  index: number;
  totalCount: number;
  scrollTop: number;
  viewportHeight: number;
  itemHeight: number;
}

const DEFAULT_OVERSCAN = 8;
const DEFAULT_FALLBACK_COUNT = 40;

export function computeVisibleWindow(params: VisibleWindowParams): VisibleWindow {
  const totalCount = Math.max(0, Math.floor(params.totalCount));
  const itemHeight = Math.max(1, params.itemHeight);
  const overscan = Math.max(0, Math.floor(params.overscan ?? DEFAULT_OVERSCAN));
  const fallbackCount = Math.max(1, Math.floor(params.fallbackCount ?? DEFAULT_FALLBACK_COUNT));
  const totalHeight = totalCount * itemHeight;

  if (totalCount === 0) {
    return {
      startIndex: 0,
      endIndex: 0,
      topSpacerHeight: 0,
      bottomSpacerHeight: 0,
      totalHeight: 0,
    };
  }

  const rawViewport = Number.isFinite(params.viewportHeight) ? params.viewportHeight : 0;
  const rawScrollTop = Number.isFinite(params.scrollTop) ? params.scrollTop : 0;

  // Safe initial paint / headless test fallback when container has not yet reported height
  if (rawViewport <= 0) {
    const endIndex = Math.min(totalCount, fallbackCount);
    return {
      startIndex: 0,
      endIndex,
      topSpacerHeight: 0,
      bottomSpacerHeight: Math.max(0, (totalCount - endIndex) * itemHeight),
      totalHeight,
    };
  }

  const maxScrollTop = Math.max(0, totalHeight - rawViewport);
  const clampedScrollTop = Math.min(Math.max(0, rawScrollTop), maxScrollTop);

  const visibleStart = Math.floor(clampedScrollTop / itemHeight);
  const visibleEnd = Math.ceil((clampedScrollTop + rawViewport) / itemHeight);

  const startIndex = Math.max(0, visibleStart - overscan);
  const endIndex = Math.min(totalCount, visibleEnd + overscan);

  return {
    startIndex,
    endIndex,
    topSpacerHeight: startIndex * itemHeight,
    bottomSpacerHeight: Math.max(0, (totalCount - endIndex) * itemHeight),
    totalHeight,
  };
}

/**
 * Computes the target `scrollTop` to bring `index` smoothly into view,
 * or returns `null` if the row is already fully visible inside the viewport.
 */
export function computeScrollTopForIndex(params: ScrollIntoViewParams): number | null {
  const totalCount = Math.max(0, Math.floor(params.totalCount));
  if (totalCount === 0 || params.index < 0 || params.index >= totalCount) {
    return null;
  }

  const itemHeight = Math.max(1, params.itemHeight);
  const viewportHeight = Number.isFinite(params.viewportHeight) ? params.viewportHeight : 0;
  if (viewportHeight <= 0) {
    return null;
  }

  const totalHeight = totalCount * itemHeight;
  const maxScrollTop = Math.max(0, totalHeight - viewportHeight);
  const currentTop = Math.min(
    Math.max(0, Number.isFinite(params.scrollTop) ? params.scrollTop : 0),
    maxScrollTop,
  );

  const itemTop = params.index * itemHeight;
  const itemBottom = itemTop + itemHeight;

  if (itemTop >= currentTop && itemBottom <= currentTop + viewportHeight) {
    return null;
  }

  const centered = itemTop - Math.max(0, Math.floor((viewportHeight - itemHeight) / 2));
  return Math.min(maxScrollTop, Math.max(0, centered));
}
