/**
 * Open a URL that still has to be fetched in a new tab. The tab is opened at
 * once, inside the click, because a popup blocker refuses one opened after an
 * await; it is closed again when no URL comes. Resolves to the opened URL, or
 * `null` when nothing was opened. Call from a click handler; never rejects.
 */
export async function openInNewTab(
  pending: Promise<string | null>,
): Promise<string | null> {
  const page = window.open("about:blank", "_blank");
  if (page) page.opener = null;
  const url = await pending.catch(() => null);
  if (page && url) {
    page.location.replace(url);
    return url;
  }
  page?.close();
  return null;
}
