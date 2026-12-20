<?php

// SPDX-License-Identifier: BSD-2-Clause

namespace OPNsense\Unravel\Api;

use OPNsense\Base\ApiControllerBase;
use OPNsense\Core\Backend;

class ServiceController extends ApiControllerBase
{
    private function run(string $action, int $arguments)
    {
        $this->throwReadOnly();
        if (
            !$this->request->isPost() || $arguments || str_contains($this->request->getURI(), '?')
            || $this->request->getPost() || !empty($_FILES)
            || !preg_match('/^\s*(?:\{\s*\})?\s*$/D', $this->request->getRawBody())
        ) {
            $this->response->setStatusCode(400);
            return ['status' => 'failed', 'reason' => 'invalid_request'];
        }

        $result = json_decode((new Backend())->configdRun("unravel $action", false, 40, 2), true);
        return is_array($result) && isset($result['status'], $result['reason'])
            ? $result : ['status' => 'failed', 'reason' => 'backend_unavailable'];
    }

    public function validateAction()
    {
        return $this->run('validate', func_num_args());
    }

    public function reconfigureAction()
    {
        return $this->run('reconfigure', func_num_args());
    }

    public function startAction()
    {
        return $this->run('start', func_num_args());
    }

    public function stopAction()
    {
        return $this->run('stop', func_num_args());
    }
}
