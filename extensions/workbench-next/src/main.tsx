import './host';
import '@tokens';
import './generated/tailwind.css';
import '@pipeline/styles.css';
import './super.css';

import { StrictMode } from 'react';
import { QueryClientProvider } from '@tanstack/react-query';
import { createRoot } from 'react-dom/client';

import { queryClient } from '@pipeline/queries';
import { readConsoleUrl } from './host';
import { SuperToday } from './Today';

void readConsoleUrl();

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <SuperToday />
    </QueryClientProvider>
  </StrictMode>
);
