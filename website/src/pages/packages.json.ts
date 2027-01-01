import type { APIRoute } from "astro";
import { getPackageSearchIndex } from "../lib/packages";

export const GET: APIRoute = () => Response.json(getPackageSearchIndex());
