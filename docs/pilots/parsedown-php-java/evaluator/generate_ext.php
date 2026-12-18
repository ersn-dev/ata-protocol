<?php
// Build the extended differential suite (secondary metric, pre-registered in issue #24).
//   php generate_ext.php <Parsedown.php> <spec.txt> <upstream test/data dir> <out cases_ext.json>
// Inputs: upstream test/data/*.md, every CommonMark spec example (vendor/commonmark-spec, CC BY-SA 4.0,
// John MacFarlane; see its README.md) and seeded mutations of both.
// Expected output comes from the original Parsedown.php. Inputs that raise a PHP diagnostic or an
// exception, or whose output is not valid UTF-8, are dropped and counted.
error_reporting(E_ALL);
ini_set('display_errors', '0');
mb_internal_encoding('UTF-8');

const SEED = 24;
const MUTATIONS_PER_KIND = 50;

final class Diag { static bool $hit = false; }
set_error_handler(function () { Diag::$hit = true; return true; });

[$_, $pd, $specFile, $upstreamDir, $dst] = $argv;
require $pd;

/** @return array{0:string,1:string}[] [category, markdown] */
function spec_examples(string $file): array {
    $out = [];
    $section = 'preamble';
    $in = false; $buf = [];
    foreach (explode("\n", file_get_contents($file)) as $line) {
        if (!$in && preg_match('/^#{1,2} (.+)$/', $line, $m)) { $section = trim($m[1]); continue; }
        if (!$in && $line === str_repeat('`', 32) . ' example') { $in = true; $buf = []; continue; }
        if ($in && $line === '.') {
            $out[] = ['spec:' . strtolower(preg_replace('/[^A-Za-z0-9]+/', '_', $section)), str_replace('→', "\t", implode("\n", $buf) . ($buf ? "\n" : ''))];
            $in = 'html'; continue;
        }
        if ($in === 'html') { if ($line === str_repeat('`', 32)) { $in = false; } continue; }
        if ($in) { $buf[] = $line; }
    }
    return $out;
}

$seeds = [];
$files = glob(rtrim($upstreamDir, '/') . '/*.md');
sort($files, SORT_STRING);
foreach ($files as $f) {
    $s = file_get_contents($f);
    if (mb_check_encoding($s, 'UTF-8')) { $seeds[] = ['upstream:' . basename($f, '.md'), $s, 'upstream']; }
}
foreach (spec_examples($specFile) as [$cat, $md]) { $seeds[] = [$cat, $md, 'spec']; }

$cases = [];
$n = 0;
foreach ($seeds as [$cat, $md, $src]) {
    $cases[] = ['id' => sprintf('%s_%04d', $src, $n++), 'category' => $src === 'upstream' ? 'upstream' : $cat,
                'steps' => [['op' => 'text', 'arg' => $md]]];
}

mt_srand(SEED, MT_RAND_MT19937);
$pick = fn () => $seeds[mt_rand(0, count($seeds) - 1)][1];
$inserts = ["é", "ß", "日本語", "😀", "\u{00A0}", "\u{200B}", "İ"];
$kinds = [
    'crlf' => fn ($s) => [['op' => 'text', 'arg' => str_replace("\n", "\r\n", $s)]],
    'tabs' => function ($s) {
        $l = explode("\n", $s);
        foreach ($l as $i => $x) { if ($i % 2 === 1) { $l[$i] = "\t" . $x; } }
        return [['op' => 'text', 'arg' => implode("\n", $l)]];
    },
    'unicode' => function ($s) use ($inserts) {
        $p = mt_rand(0, mb_strlen($s));
        return [['op' => 'text', 'arg' => mb_substr($s, 0, $p) . $inserts[mt_rand(0, count($inserts) - 1)] . mb_substr($s, $p)]];
    },
    'truncate' => fn ($s) => [['op' => 'text', 'arg' => mb_substr($s, 0, mb_strlen($s) > 1 ? mt_rand(1, mb_strlen($s) - 1) : 1)]],
    'concat' => fn ($s) => [['op' => 'text', 'arg' => $s . "\n" . $pick()]],
    'escaped' => fn ($s) => [['op' => 'setMarkupEscaped', 'arg' => true], ['op' => 'text', 'arg' => $s]],
    'line' => fn ($s) => [['op' => 'line', 'arg' => explode("\n", $s)[0]]],
];
foreach ($kinds as $kind => $mut) {
    for ($i = 0; $i < MUTATIONS_PER_KIND; $i++) {
        $cases[] = ['id' => sprintf('mutation_%s_%02d', $kind, $i), 'category' => 'mutation:' . $kind, 'steps' => $mut($pick())];
    }
}

$kept = [];
$dropped = ['php_diagnostic' => 0, 'exception' => 0, 'invalid_utf8_output' => 0];
foreach ($cases as $c) {
    Diag::$hit = false;
    try {
        $p = new Parsedown();
        $exp = [];
        foreach ($c['steps'] as $s) {
            if ($s['op'] === 'setMarkupEscaped') { $p->setMarkupEscaped($s['arg']); }
            else { $exp[] = $p->{$s['op']}($s['arg']); }
        }
    } catch (Throwable $e) { $dropped['exception']++; continue; }
    if (Diag::$hit) { $dropped['php_diagnostic']++; continue; }
    foreach ($exp as $e) { if (!mb_check_encoding($e, 'UTF-8')) { $dropped['invalid_utf8_output']++; continue 2; } }
    $c['expected'] = $exp;
    $kept[] = $c;
}

$doc = [
    'suite' => 'extended',
    'parsedown_sha' => getenv('PARSEDOWN_SHA') ?: 'unknown',
    'spec_sha256' => hash_file('sha256', $specFile),
    'seed' => SEED,
    'dropped' => $dropped,
    'cases' => $kept,
];
file_put_contents($dst, json_encode($doc, JSON_PRETTY_PRINT | JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR) . "\n");
echo 'wrote ' . count($kept) . ' cases, dropped ' . json_encode($dropped) . "\n";
