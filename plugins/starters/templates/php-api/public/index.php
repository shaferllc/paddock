<?php

header('Content-Type: application/json');
echo json_encode(['ok' => true, 'path' => parse_url($_SERVER['REQUEST_URI'], PHP_URL_PATH)]);
