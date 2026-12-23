import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const pkg = "com.fahadali.oneos.core.root";
const classes = ["OneiosScriptTest", "StageScriptTest"];
const count = 10;
// Priorities from Linux job 154422138279. They affect scheduling, not coverage.
const weights = new Map([
  ["StageScriptTest.galaxyS26S24UltraAndS23sTakeTheSUltraSets", 397],
  ["StageScriptTest.oneUi95OnOneUi8OnlyInTheTesterScript", 257],
  ["OneiosScriptTest.aCheckRunsTheStagedToolAndReportsItsOutputAndExitCode", 245],
  ["StageScriptTest.switchingTheFoldBetweenColorOsAndPixelLeavesNoOtherSetsFiles", 144],
  ["StageScriptTest.mediaChipChoiceIsScopedToOneUi95", 91],
  ["StageScriptTest.keepRefusesAnotherImagesGuestData", 79],
  ["StageScriptTest.nowPlayingChoiceIsScopedToPixel18", 63],
  ["StageScriptTest.pixelImageWithItsSetOnTheFold", 63],
  ["StageScriptTest.interruptedUpdateRetainsItsIdentityAndDataThroughRepeatedRetries", 55],
  ["StageScriptTest.anOldStageIsRenamedAndPreparesAgainWithItsData", 55],
  ["StageScriptTest.recoverAfterAPixelSessionSaysWhatItRestored", 52],
  ["StageScriptTest.anOldStageMovedAsideOnItsFirstVerbKeepsTheRootScript", 50],
  ["StageScriptTest.keepFilesRecordsOnlyIdenticalStageFilesAndFinishStillChecksThem", 44],
  ["StageScriptTest.launchRefusesWhatChangedAfterPreparing", 37],
  ["StageScriptTest.aHideableImagesLaunchWritesItsGoogleServicesChoice", 34],
  ["StageScriptTest.fullLogsChoiceIsWrittenOnlyAfterLaunchChecks", 33],
]);

function inventory(source, klass) {
  const annotations = [...source.matchAll(/^[ \t]*@Test\b/gm)];
  const cases = [...source.matchAll(/^[ \t]*@Test[ \t]*\r?\n[ \t]*fun[ \t]+(\w+)[ \t]*\(/gm)]
    .map(([, name]) => klass + "." + name);
  assert(cases.length > 0 && cases.length === annotations.length, "Unexpected @Test syntax in " + klass);
  assert.equal(new Set(cases).size, cases.length, "Repeated test in " + klass);
  return cases;
}

function weight(test) {
  return weights.get(test) ?? (test.startsWith("Stage") ? 27 : 8);
}

function plan(tests) {
  const shards = Array.from({ length: count }, (_, i) => ({ i, load: 0, cases: [] }));
  for (const test of [...tests].sort((a, b) => weight(b) - weight(a) || a.localeCompare(b, "en"))) {
    const shard = shards.reduce((best, s) => s.load < best.load ? s : best);
    shard.cases.push(test);
    shard.load += weight(test);
  }
  assert(shards.every((s) => s.cases.length), "Empty shard");
  return shards.map((s) => s.cases);
}

// These pre-existing integration tests require a separately supplied native
// tool or firmware profile. Never allow a skip with all its fixtures requested.
const optional = new Map([
  ["OneiosScriptTest.confAgainstTheRealTool", ["ONEIOS_TOOL_CONF"]],
  ["OneiosScriptTest.makeIOSImageRunsTheAppsRequestsAgainstTheRealTool", ["ONEIOS_TOOL_SERVE"]],
  ["OneiosScriptTest.theKernelUpdateFetchesFromAppleDecodesAndCachesOnThePhone", ["ONEIOS_TOOL_SERVE", "ONEIOS_PROFILE"]],
]);

function result(xml, klass, env = process.env) {
  const entries = [...xml.matchAll(/<testcase\b([^>]*?)(?:\/>|>([\s\S]*?)<\/testcase>)/g)];
  assert.equal(entries.length, [...xml.matchAll(/<testcase\b/g)].length, "Unparsed testcase");
  return entries.map(([, attrs, body]) => {
    assert(!/<(?:failure|error)\b/.test(body ?? ""), "Failed " + attrs);
    const name = attrs.match(/\bname="(\w+)"/)?.[1];
    const foundClass = attrs.match(/\bclassname="([^"]+)"/)?.[1];
    assert(name && foundClass === pkg + "." + klass, "Unexpected testcase: " + attrs);
    const test = klass + "." + name;
    if (/<skipped\b/.test(body ?? "")) {
      assert(optional.get(test)?.some((key) => !env[key]), "Unexpected skipped test: " + test);
      console.log("Optional integration fixture not supplied: " + test);
    }
    return test;
  });
}

const [mode, index] = process.argv.slice(2);
if (mode === "self-test") {
  const cases = inventory(Array.from({ length: 20 }, (_, i) => "    @Test\n    fun t" + i + "() {}").join("\n"), classes[0]);
  assert.deepEqual(plan(cases).flat().sort(), cases.sort());
  assert.throws(() => inventory("    @Test(timeout = 4)\n    fun t() {}", classes[0]));
  const attrs = 'name="test" classname="' + pkg + '.' + classes[0] + '"';
  assert.deepEqual(result("<testcase " + attrs + "/>", classes[0]), [classes[0] + ".test"]);
  assert.throws(() => result("<testcase " + attrs + "><skipped/></testcase>", classes[0]));
  for (const [test, vars] of optional) {
    const [klass, method] = test.split(".");
    const xml = '<testcase name="' + method + '" classname="' + pkg + '.' + klass + '"><skipped/></testcase>';
    assert.deepEqual(result(xml, klass, {}), [test]);
    const supplied = Object.fromEntries(vars.map((key) => [key, "/fixture"]));
    assert.throws(() => result(xml, klass, supplied));
    assert.throws(() => result(xml.replace("<skipped/>", "<failure/>"), klass, {}));
  }
} else {
  assert(/^[0-9]$/.test(index ?? ""), "Invalid shard index");
  const paths = "core/root/src/test/kotlin/" + pkg.replaceAll(".", "/") + "/";
  const cases = classes.flatMap((klass) => inventory(readFileSync(paths + klass + ".kt", "utf8"), klass));
  const expected = plan(cases)[Number(index)];
  if (mode === "list") {
    for (const test of expected) console.log(pkg + "." + test);
  } else if (mode === "verify") {
    for (const klass of classes) {
      const assigned = expected.filter((test) => test.startsWith(klass + "."));
      if (!assigned.length) continue;
      const xml = readFileSync("core/root/build/test-results/testDebugUnitTest/TEST-" + pkg + "." + klass + ".xml", "utf8");
      assert.deepEqual(result(xml, klass).sort(), assigned.sort(), "Missing, extra or repeated " + klass + " result");
    }
    console.log("Verified " + expected.length + " shell test results on shard " + index);
  } else {
    throw new Error("Expected list or verify");
  }
}
