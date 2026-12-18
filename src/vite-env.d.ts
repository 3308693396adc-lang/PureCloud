/// <reference types="vite/client" />

declare module "pdfjs-dist/build/pdf.worker.min.js" {
  export const WorkerMessageHandler: unknown;
  const workerExport: { WorkerMessageHandler?: unknown };
  export default workerExport;
}
