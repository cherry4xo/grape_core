import { addListener } from './peer-state';

export type UnlistenFn = () => void;

export async function listen<T>(
  event: string,
  handler: (event: { payload: T }) => void,
): Promise<UnlistenFn> {
  return addListener(event, handler as (event: { payload: unknown }) => void);
}

export async function emit(): Promise<void> {
  // no-op in browser mode
}
