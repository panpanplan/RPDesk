/** Local changes take precedence over a remote response received in flight. */
export function shouldApplyRemote(local: string | null, baseline: string | null, remote: string): boolean {
  return remote.length > 0 && local === baseline && local !== remote;
}

/** Empty or non-text clipboard contents are never sent. */
export function hasLocalChange(local: string | null, baseline: string | null): local is string {
  return local !== null && local.length > 0 && local !== baseline;
}
