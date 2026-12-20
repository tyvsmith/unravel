<?php

// SPDX-License-Identifier: BSD-2-Clause

namespace OPNsense\Unravel\Api;

use OPNsense\Base\ApiControllerBase;
use OPNsense\Core\Backend;

class StatusController extends ApiControllerBase
{
    private function read(string $action, int $arguments)
    {
        $this->response->setHeader('Cache-Control', 'no-store');
        if (
            !$this->request->isGet() || $arguments || str_contains($this->request->getURI(), '?')
            || $this->request->getRawBody() !== '' || !empty($_FILES)
        ) {
            $this->response->setStatusCode(400);
            return ['reason' => 'invalid_request'];
        }
        $result = json_decode((new Backend())->configdRun("unravel $action", false, 7, 2), true);
        return ($result['version'] ?? null) === 1 ? $result : [
            'version' => 1, 'mode' => null, 'enabled' => null,
            'service' => 'unknown', 'health' => 'unknown', 'reason' => 'backend_unavailable',
            'snapshot_state' => 'missing', 'age_ms' => null, 'snapshot' => null,
            'bindings' => ['download' => null, 'upload' => null]
        ];
    }

    public function getAction()
    {
        return $this->read('status', func_num_args());
    }

    public function diagnosticsAction()
    {
        return $this->read('diagnostics', func_num_args());
    }
}
