---
title: Shapes
section: concepts
order: 3
summary: mmdb infers the structure of every document and uses it for storage, pruning and introspection, with no schema declared.
---

A shape is the ordered set of `(path, type)` pairs a document contains. Arrays contribute `path[]` with the element type and nested maps are flattened into dotted paths. Shapes are interned in the catalog with a 32-bit id, and every stored document starts with its shape id.

```json
{"name": "Ada", "n": 1, "tags": ["a", "b"], "items": [{"p": 1.5}, {"p": 2.5, "q": true}], "addr": {"zip": "560001"}}
```

has the shape

```text
addr.zip: text, items: array, items[].p: float, items[].q: bool, n: int, name: text, tags: array, tags[]: text
```

## What shapes buy you

- **Introspection.** `{"shapes": "users"}` returns every shape in the collection with its document count and a per-path type histogram. Schema drift shows up as a new shape.
- **Projection pushdown.** When a query needs few top-level fields and a document's shape is much wider, the engine decodes only those fields through the MCV offset table.
- **Statistics for the planner.** The planner knows which shapes contain a path at all.

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"shapes": "users"}'
```
```cli
mmdb exec ./data '{"shapes": "users"}'
```
```js
const s = await db.collection("users").shapes();
console.log(s.documents, s.shapes.length, s.paths["addr.city"]);
```
:::

```json
{"collection": "users", "documents": 3,
 "shapes": [{"id": 1, "count": 2, "fields": [{"path": "addr.city", "type": "text"}, {"path": "age", "type": "int"}, {"path": "name", "type": "text"}, {"path": "tags", "type": "array"}, {"path": "tags[]", "type": "text"}]}, {"id": 2, "count": 1, "fields": [...]}],
 "paths": {"addr.city": {"text": 2}, "age": {"int": 3}, "name": {"text": 3}, "tags": {"array": 3}, "tags[]": {"text": 3}}}
```

Shapes are a storage and planning concept; they never reject a document. Use [validation](@/guides/validation.html) when you want enforcement.
