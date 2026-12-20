<?php

// SPDX-License-Identifier: BSD-2-Clause

namespace OPNsense\Unravel\Api;

use OPNsense\Unravel\Unravel;
use OPNsense\Base\ApiMutableModelControllerBase;
use OPNsense\Core\Config;

class SettingsController extends ApiMutableModelControllerBase
{
    protected static $internalModelName = 'unravel';
    protected static $internalModelClass = Unravel::class;

    public function getAction()
    {
        if (
            !$this->request->isGet() || func_num_args() || str_contains($this->request->getURI(), '?')
            || $this->request->getRawBody() !== '' || !empty($_FILES)
        ) {
            $this->response->setStatusCode(400);
            return ['reason' => 'invalid_request'];
        }
        return parent::getAction();
    }

    public function setAction()
    {
        $this->throwReadOnly();
        $post = $this->request->getPost();
        $invalid = ['result' => 'failed', 'validations' => ['unravel' => gettext('Invalid settings request.')]];
        if (
            !$this->request->isPost() || func_num_args() || str_contains($this->request->getURI(), '?')
            || !empty($_FILES) || array_keys($post) !== ['unravel']
            || !is_array($post['unravel']) || empty($post['unravel'])
        ) {
            return $invalid;
        }
        Config::getInstance()->lock();
        $model = $this->getModel();
        $fields = $model->getFlatNodes();
        foreach ($post['unravel'] as $key => $value) {
            if (!isset($fields[$key]) || !(is_string($value) || is_int($value)) || strlen((string)$value) > 95) {
                return $invalid;
            }
        }
        $model->setNodes($post['unravel']);
        $result = $this->validate();
        return empty($result['result']) ? $this->save(false, true) : $result;
    }
}
