import { getCollection } from "astro:content";
import type { APIRoute } from "astro";
import { buildDocsSearchItems } from "../lib/docsContent";

export const GET: APIRoute = async () =>
    Response.json(buildDocsSearchItems(await getCollection("docs")));
