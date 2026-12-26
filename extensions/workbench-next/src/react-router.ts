// The little of the console's router its shared pieces ask for (ui/Presence.tsx): here the page is always Today.
const state = { location: { pathname: '/today', href: '/today', search: {}, hash: '' } };

export function useRouterState<T = typeof state>(options?: { select?: (s: typeof state) => T }): T {
  return options?.select ? options.select(state) : (state as T);
}
