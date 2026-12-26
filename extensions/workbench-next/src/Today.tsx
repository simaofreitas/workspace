import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ExternalLink, Info, RefreshCw } from 'lucide-react';

import { api, type TodayItem } from '@pipeline/api';
import { ago } from '@pipeline/format';
import { pageQueries } from '@pipeline/queries';
import { TodayList } from '@pipeline/TodayList';
import { Failed, Notice, Skeleton } from '@pipeline/ui/Page';

// The console's Today page (web/src/Today.tsx) for a narrow sidebar: its list as it is, under a header that keeps only
// what fits. What's new, Slack and assigned issues stay on the web page, which the header opens.
export function SuperToday() {
  const client = useQueryClient();
  const page = useQuery({
    ...pageQueries.today(),
    refetchInterval: (query) => (query.state.data?.building ? 30_000 : 120_000),
  });
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState('');
  const run = async (key: string, work: () => Promise<{ note: string }>) => {
    setBusy(key);
    try {
      const { note } = await work();
      if (note) setNotice(note);
    } catch (error) {
      setNotice((error as Error).message);
    } finally {
      setBusy('');
      void client.invalidateQueries({ queryKey: ['today'] });
    }
  };
  const x = page.data;
  const b = x?.briefing;
  return (
    <main className='super-page grid gap-3'>
      <header className='flex items-center gap-2'>
        <h1 className='m-0 text-[17px]'>Today</h1>
        {b && (
          <span className='text-muted inline-flex' title={`Built ${ago(b.built)} · ${b.summary}`}>
            <Info size={14} aria-label={`Built ${ago(b.built)}. ${b.summary}`} />
          </span>
        )}
        <span className='ml-auto flex items-center gap-1'>
          <button
            type='button'
            className='tool icon-only'
            title='Read Today again'
            disabled={page.isFetching}
            onClick={() => void page.refetch()}
          >
            <RefreshCw size={14} className={page.isFetching ? 'animate-spin' : undefined} aria-hidden />
          </button>
          <a className='tool icon-only' href='/today' title='Open Today in the pipeline'>
            <ExternalLink size={14} aria-hidden />
          </a>
        </span>
      </header>
      <Notice text={notice} onClear={() => setNotice('')} />
      {page.isError && <Failed query={page} />}
      {!x && !page.isError && <Skeleton />}
      {x && !x.enabled && <p className='quiet'>Today isn't on for you yet. Ask Simao or Paul to turn it on.</p>}
      {x?.enabled && !x.set_up && <p className='quiet'>Today isn't set up for you yet.</p>}
      {x?.set_up && !b && (
        <p className='quiet'>
          {x.building
            ? "Today's briefing is being built. It shows here once it's ready."
            : 'Your first briefing comes tomorrow at 06:00 UTC.'}
        </p>
      )}
      {x?.building && b && <p className='quiet'>A new briefing is being built. This one shows until it's ready.</p>}
      {x?.set_up && (b || x.open_work.length > 0) && (
        <TodayList
          x={x}
          busy={busy}
          onNote={setNotice}
          onRerun={(i: TodayItem) => run(`rerun:${i.id}`, () => api.rerun(i.rerun, i.title))}
          onAskBot={(i: TodayItem) => i.ask_bot && run(`bot:${i.id}`, () => api.askBot(i.ask_bot!.repo, i.ask_bot!.number))}
        />
      )}
    </main>
  );
}
