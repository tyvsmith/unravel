<?php

// SPDX-License-Identifier: BSD-2-Clause

namespace OPNsense\Unravel;

use OPNsense\Base\BaseModel;
use OPNsense\Base\Messages\Message;

class Unravel extends BaseModel
{
    public function performValidation($validateFullModel = false)
    {
        $messages = parent::performValidation($validateFullModel);
        $enabled = (string)$this->enabled === '1';
        $addresses = explode(',', (string)$this->reflectors);
        if ($enabled || (string)$this->reflectors !== '') {
            $valid = count($addresses) >= 3 && count($addresses) <= 6
                && count($addresses) === count(array_unique($addresses));
            foreach ($addresses as $address) {
                $valid = $valid && filter_var($address, FILTER_VALIDATE_IP, FILTER_FLAG_IPV4)
                    && !preg_match('/^(0|127|169\.254|22[4-9]|23\d|24\d|25\d)\./', $address);
            }
            if (!$valid) {
                $messages->appendMessage(new Message(
                    gettext('Enter three to six distinct unicast IPv4 addresses separated by commas.'),
                    'reflectors'
                ));
            }
        }
        if (!$enabled) {
            return $messages;
        }

        if ((string)$this->interface === '') {
            $messages->appendMessage(new Message(gettext('Select a WAN.'), 'interface'));
        }
        // ModelRelationField filters enabled rules. Validate resolves the live queue and pipe.
        foreach (['download', 'upload'] as $direction) {
            $field = $direction . '_rule';
            $uuid = (string)$this->{$field};
            if ((string)$this->control === '1' && ($uuid === '' || (string)$this->{$direction . '_scheduler'} !== 'cake')) {
                $messages->appendMessage(new Message(gettext('Rate control requires a CAKE rule in each direction.'), $field));
            }
            if ($uuid === '') {
                continue;
            }
            $base = (int)(string)$this->{$direction . '_base'};
            $min = (int)(string)$this->{$direction . '_min'};
            $max = (int)(string)$this->{$direction . '_max'};
            if ($base * $min < 100 || $max < 100 || $base * $max > 429496700) {
                $messages->appendMessage(new Message(
                    gettext('Provide a base and maximum. Keep the resulting range within 1 to 4294967 kbit/s.'),
                    $direction . '_base'
                ));
            }
        }
        if ((string)$this->download_rule === '' && (string)$this->upload_rule === '') {
            $messages->appendMessage(new Message(gettext('Select at least one rule.'), 'download_rule'));
        } elseif ((string)$this->download_rule === (string)$this->upload_rule) {
            $messages->appendMessage(new Message(gettext('Select distinct rules.'), 'upload_rule'));
        }
        return $messages;
    }
}
