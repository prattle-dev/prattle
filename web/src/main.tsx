import { QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider } from '@tanstack/react-router';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { onSignedOut } from './api/client.ts';
import { queryClient } from './api/queries.ts';
import { TipProvider, Toaster } from './components/ui.tsx';
import { router } from './router.tsx';
import './styles.css';

onSignedOut(() => queryClient.setQueryData(['me'], null));

let app = <RouterProvider router={router} />;

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <TipProvider>
        {app}
        <Toaster />
      </TipProvider>
    </QueryClientProvider>
  </StrictMode>,
);
