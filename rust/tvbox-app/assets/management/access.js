// Local management authentication is deliberately memory-only. No access code
// or WebDAV credential is written to cookies, browser storage, or the console.
(function () {
    'use strict';
    $.ajaxPrefilter(function (options, original, xhr) {
        var address = document.createElement('a');
        address.href = options.url;
        if (address.protocol !== window.location.protocol || address.host !== window.location.host) {
            xhr.abort();
            return;
        }
        var previous = options.beforeSend;
        options.beforeSend = function (request, settings) {
            var input = document.getElementById('management_access_code');
            var code = input ? input.value.trim() : '';
            if (!code) {
                if (typeof warnToast === 'function') warnToast('请先输入电视端显示的访问码');
                return false;
            }
            request.setRequestHeader('X-TVBox-Code', code);
            return !previous || previous.call(this, request, settings) !== false;
        };
        if (!options.timeout) options.timeout = 15000;
    });
})();
