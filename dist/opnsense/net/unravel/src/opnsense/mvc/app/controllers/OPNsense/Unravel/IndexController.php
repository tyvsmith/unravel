<?php

// SPDX-License-Identifier: BSD-2-Clause

namespace OPNsense\Unravel;

class IndexController extends \OPNsense\Base\IndexController
{
    public function settingsAction()
    {
        $this->view->settings = $this->getForm('settings');
        $this->view->pick('OPNsense/Unravel/settings');
    }

    public function serviceAction()
    {
        $this->view->pick('OPNsense/Unravel/service');
    }

    public function statusAction()
    {
        $this->view->pick('OPNsense/Unravel/status');
    }
}
