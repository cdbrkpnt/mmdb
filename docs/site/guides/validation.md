---
title: Validation with JSON Schema
section: guides
order: 16
summary: Enforce document structure on write with a JSON Schema subset, and check existing data with $validate.
---

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"createCollection": "users", "options": {"validation": {
  "type": "object",
  "required": ["email", "name"],
  "properties": {
    "email": {"type": "string", "pattern": "^[^@]+@[^@]+$"},
    "name": {"type": "string", "minLength": 1},
    "age": {"type": "integer", "minimum": 0, "maximum": 150},
    "tags": {"type": "array", "items": {"type": "string"}, "uniqueItems": true},
    "joined": {"type": "timestamp"}
  },
  "additionalProperties": false
}}}'
curl -s -XPOST localhost:7777/v1/db -d '{"insert": "users", "docs": [{"name": "", "email": "nope"}]}'
```
```cli
mmdb exec ./data '{"insert": "users", "docs": [{"name": "", "email": "nope"}]}'
```
```js
await db.execute({ createCollection: "users", options: { validation: schema } });
```
:::

```json
{"error": {"code": "validation", "message": "$.name: length 0 < minLength 1; $.email: does not match pattern ^[^@]+@[^@]+$", "status": 400}}
```

## Supported keywords

`type` (JSON types plus mmdb types such as `timestamp`, `vector`, `ref`, `geo`), `properties`, `required`, `additionalProperties` (boolean or schema), `items`, `minItems`, `maxItems`, `uniqueItems`, `enum`, `const`, `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `minLength`, `maxLength`, `pattern`, `minProperties`, `anyOf`, `allOf`, `oneOf`, `not`, `nullable`.

Not supported: `$ref`, `definitions`, `format`, `dependencies`, `patternProperties`.

## Checking existing data

```json
{"aggregate": "users", "pipeline": [{"$validate": {"schema": {...}}}, {"$match": {"_valid": false}}, {"$project": {"_errors": 1}}]}
```

`$validate` annotates each document with `_valid` and `_errors` without rejecting anything. `$jsonSchema` is also a filter operator.

## Changing a schema

Validation is metadata: updating it with `createCollection` is not possible on an existing collection today; use `$validate` to find violations, then recreate or migrate. (A `setValidation` operation is planned.)
