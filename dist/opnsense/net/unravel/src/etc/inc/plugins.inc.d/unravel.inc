<?php

// SPDX-License-Identifier: BSD-2-Clause

function unravel_configure()
{
    return [
        'monitor' => ['unravel_guard'],
        'newwanip' => ['unravel_guard'],
    ];
}

function unravel_guard($verbose = false)
{
    if (is_file('/var/run/unravel/unravel.json')) {
        (new \OPNsense\Core\Backend())->configdRun('unravel guard', true, 2, 1);
    }
}
