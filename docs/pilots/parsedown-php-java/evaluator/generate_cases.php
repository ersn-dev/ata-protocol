<?php
// Freeze cases.json from the original Parsedown.php.
//   php generate_cases.php <cases.src.json> <Parsedown.php> <out cases.json>
//   php generate_cases.php --verify <cases.json> <Parsedown.php>
// Any PHP diagnostic (warning, notice, deprecation) aborts: expected output must be clean.
error_reporting(E_ALL);
ini_set('display_errors', '0');
set_error_handler(function ($no, $str, $file, $line) {
    fwrite(STDERR, "PHP diagnostic: [$no] $str at $file:$line\n");
    exit(3);
});

function run_steps(string $parsedown, array $steps): array {
    $p = new Parsedown();
    $out = [];
    foreach ($steps as $s) {
        switch ($s['op']) {
            case 'setMarkupEscaped': $p->setMarkupEscaped($s['arg']); break;
            case 'text': $out[] = $p->text($s['arg']); break;
            case 'line': $out[] = $p->line($s['arg']); break;
            default: fwrite(STDERR, "bad op {$s['op']}\n"); exit(2);
        }
    }
    return $out;
}

if (($argv[1] ?? '') === '--verify') {
    [$_, $_, $casesFile, $pd] = $argv;
    require $pd;
    $doc = json_decode(file_get_contents($casesFile), true, 512, JSON_THROW_ON_ERROR);
    $pass = 0;
    foreach ($doc['cases'] as $c) {
        if (run_steps($pd, $c['steps']) === $c['expected']) { $pass++; }
        else { fwrite(STDERR, "FAIL {$c['id']}\n"); }
    }
    $n = count($doc['cases']);
    echo "php-original: $pass/$n\n";
    exit($pass === $n ? 0 : 1);
}

[$_, $src, $pd, $dst] = $argv;
require $pd;
$doc = json_decode(file_get_contents($src), true, 512, JSON_THROW_ON_ERROR);
$ids = [];
foreach ($doc['cases'] as &$c) {
    if (isset($ids[$c['id']])) { fwrite(STDERR, "duplicate id {$c['id']}\n"); exit(2); }
    $ids[$c['id']] = true;
    $c['expected'] = run_steps($pd, $c['steps']);
}
unset($c);
$doc['parsedown_sha'] = getenv('PARSEDOWN_SHA') ?: 'unknown';
$doc['generator'] = 'generate_cases.php';
file_put_contents($dst, json_encode($doc, JSON_PRETTY_PRINT | JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR) . "\n");
echo "wrote " . count($doc['cases']) . " cases\n";
