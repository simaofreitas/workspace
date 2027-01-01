import { useEffect, useState } from 'react';
import { useIsFetching, useQueryClient } from '@tanstack/react-query';
import clsx from 'clsx';
import { Maximize2, RefreshCw } from 'lucide-react';

import { ReviewChange } from '@pipeline/ReviewChange';
import { useSelectedChange } from './branch';
import { openTab } from './host';
import { SuperToday } from './Today';

type View = 'today' | 'review';

// The sidebar: Today, and the review of the change on the branch selected in Super. Selecting a branch with a pull
// request shows its review; one without shows Today. The button beside them opens the same page as a tab, where the whole
// console is.
export function Sidebar() {
  const { change, read } = useSelectedChange();
  const [picked, setPicked] = useState<View | null>(null);
  const client = useQueryClient();
  const fetching = useIsFetching() > 0;
  // Another branch: back to what it calls for.
  useEffect(() => setPicked(null), [change?.key, change?.pr]);
  const view: View = picked ?? (change ? 'review' : 'today');
  const path =
    view === 'review' && change
      ? `/reviews/change?key=${encodeURIComponent(change.key)}&pr=${encodeURIComponent(change.pr)}`
      : '/today';
  return (
    <main className='super-page grid gap-3'>
      <header className='flex items-center gap-1'>
        <span className='flex min-w-0 rounded-md bg-[var(--chip)] p-0.5 text-[12.5px]' role='tablist'>
          <Tab on={view === 'today'} onClick={() => setPicked('today')}>
            Today
          </Tab>
          <Tab on={view === 'review'} onClick={() => setPicked('review')} title={change?.title}>
            {change ? `Review #${change.number}` : 'Review'}
          </Tab>
        </span>
        <span className='ml-auto flex items-center gap-1'>
          <button
            type='button'
            className='tool icon-only'
            title='Read again'
            disabled={fetching}
            onClick={() => void client.invalidateQueries()}
          >
            <RefreshCw size={14} className={fetching ? 'animate-spin' : undefined} aria-hidden />
          </button>
          <button type='button' className='tool icon-only' title='Open in a tab' onClick={() => openTab(path)}>
            <Maximize2 size={14} aria-hidden />
          </button>
        </span>
      </header>
      {view === 'today' && <SuperToday />}
      {view === 'review' &&
        (change ? (
          <ReviewChange key={`${change.key}/${change.pr}`} changeKey={change.key} pr={change.pr} />
        ) : (
          <p className='quiet'>
            {read
              ? "The branch selected in Super has no pull request, so it has no review yet."
              : 'Reading the selected branch…'}
          </p>
        ))}
    </main>
  );
}

function Tab({ on, onClick, title, children }: { on: boolean; onClick: () => void; title?: string; children: string }) {
  return (
    <button
      type='button'
      role='tab'
      aria-selected={on}
      title={title}
      onClick={onClick}
      className={clsx(
        'min-w-0 truncate rounded-[5px] border-0 px-2.5 py-1',
        on ? 'bg-[var(--surface)] font-medium text-[var(--fg)] shadow-[var(--shadow-xs)]' : 'bg-transparent text-[var(--fg-2)]'
      )}
    >
      {children}
    </button>
  );
}
