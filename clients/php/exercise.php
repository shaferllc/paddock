<?php
require __DIR__ . '/paddock.php';

if (getenv('PADDOCK_EXERCISE') === 'log') {
    paddock_log('warning', 'remote slow 12 password=hunter2', 't');
    exit(0);
}

$_SERVER['REQUEST_URI'] = '/x';
paddock_dump(['a' => 1], 'lbl', 'green');
paddock_dump("bad \xB1 utf8", 'odd');
paddock_measure('work')();
paddock_query('select * from users where id = ?', [1], 12.0);
paddock_request('GET', '/hello?x=1', 201, 3.5);
paddock_exception(new RuntimeException('boom'));
if (extension_loaded('pdo_sqlite')) {
    $pdo = new PaddockPDO('sqlite::memory:');
    $pdo->exec('create table t (id int)');
    $s = $pdo->prepare('select * from t where id = ?');
    $s->execute([7]);
}
