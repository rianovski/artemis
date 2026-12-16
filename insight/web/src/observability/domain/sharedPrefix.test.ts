import assert from "node:assert/strict";
import { sharedPrefix } from "./sharedPrefix.ts";

assert.equal(sharedPrefix(["shopv2-be-cms", "shopv2-fe-web", "shopv2-be-cms"]), "shopv2-");
assert.equal(sharedPrefix(["shopv2-be-cms", "shopv2-be-inbound"]), "shopv2-be-", "cuts at the last separator they share");
assert.equal(sharedPrefix(["shopv2-be-cms", "solr-solrcloud"]), "", "no group of two");
assert.equal(sharedPrefix(["shopv2-be-cms", "shopv2-fe-web", "shop-gateway", "solr-solrcloud"]), "shopv2-", "the prefix most names share; the others stay whole");
assert.equal(sharedPrefix(["x-a", "x-b", "p", "q", "r"]), "", "a minority prefix is left alone");
assert.equal(sharedPrefix(["orders", "ordersync"]), "", "a shared start without a separator is not a prefix");
assert.equal(sharedPrefix(["api", "api"]), "", "one name is shown whole");
assert.equal(sharedPrefix(["a-b", "a-"]), "", "never leaves a name empty");
assert.equal(sharedPrefix(["", "x-a", "x-b"]), "x-", "empty names are ignored");
