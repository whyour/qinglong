import express, { type RequestHandler } from 'express';

export function frontendStatic(
  root: string,
  namespaces: string[],
): RequestHandler {
  const serve = express.static(root);
  const excluded = namespaces.map((path) => ({ path, child: `${path}/` }));
  return (req, res, next) => {
    const path = req.path;
    // API routes never resolve to the frontend build. Uploads and env.js are
    // mounted earlier; keep Express's normal static behavior for frontend URLs.
    if (
      excluded.some(
        (entry) => path === entry.path || path.startsWith(entry.child),
      )
    )
      return next();
    return serve(req, res, next);
  };
}
