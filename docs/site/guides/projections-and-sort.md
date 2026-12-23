---
title: Projections, sorting and paging
section: guides
order: 4
summary: Shape results, order them, page through them, and understand what the engine decodes.
---

## Projection

- Inclusion: `{"name": 1, "addr.city": 1}` keeps `_id` unless `"_id": 0`.
- Exclusion: `{"secret": 0}`.
- Computed: `{"total": {"$multiply": ["$price", "$qty"]}, "score": {"$meta": "textScore"}}`.

Inclusion and exclusion cannot be mixed except for `_id`.

With a plain inclusive projection the engine decodes only the projected, filtered and sorted top-level fields of each stored document when the document is much wider than the query needs (projection pushdown). Results are identical either way.

## Sort

`{"age": -1, "name": 1}`; `1`/`-1` or `"asc"`/`"desc"`. `{"$score": -1}` sorts by text relevance. Mixed types order by type class (`null < bool < numbers < text < ...`).

## Paging

`limit` and `skip` apply after sort. For deep paging prefer a keyset: sort by `_id` and filter `{"_id": {"$gt": last}}`, which the planner turns into a key range.

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"find": "users", "filter": {"_id": {"$gt": "u100"}}, "sort": {"_id": 1}, "limit": 100, "project": {"name": 1, "email": 1}}'
```
```cli
mmdb exec ./data '{"find": "users", "sort": {"age": -1}, "limit": 5, "project": {"name": 1, "age": 1}}'
```
```js
let last = null, page;
do {
  page = await db.collection("users").find(last === null ? {} : { _id: { $gt: last } }, { sort: { _id: 1 }, limit: 100 });
  last = page.length ? page[page.length - 1]._id : null;
} while (page.length === 100);
```
:::

The REST route accepts the same options as query parameters: `GET /v1/collections/users/docs?filter={...}&sort={...}&project={...}&limit=20&skip=40`.
