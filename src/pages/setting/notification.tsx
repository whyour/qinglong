import intl from 'react-intl-universal';
import React, { useEffect, useRef, useState } from 'react';
import { Input, Form, Button, Select, message } from 'antd';
import { connect, isConnectSupported } from '@azurdream/meowpush-app-connect';
import { request } from '@/utils/http';
import config from '@/utils/config';

const { Option } = Select;

function MeowPushKeyField({
  children,
  ...props
}: React.ComponentProps<typeof Input.TextArea>) {
  return (
    <div
      style={{
        display: 'flex',
        flexWrap: 'wrap',
        gap: 8,
        alignItems: 'flex-start',
      }}
    >
      <Input.TextArea {...props} style={{ flex: '1 1 210px', minWidth: 0 }} />
      {children}
    </div>
  );
}

function deploymentWebsiteUrl() {
  try {
    const { protocol, hostname, origin } = new URL(window.location.origin);
    if (
      (protocol === 'https:' || protocol === 'http:') &&
      hostname !== '127.0.0.1' &&
      hostname !== 'localhost'
    ) {
      return origin;
    }
  } catch {
    // An opaque origin cannot identify the panel's website.
  }
  return 'https://qinglong.online/';
}

const NotificationSetting = ({ data }: any) => {
  const [loading, setLoading] = useState(false);
  const [notificationMode, setNotificationMode] = useState<string>('closed');
  const [fields, setFields] = useState<any[]>([]);
  const [form] = Form.useForm();
  const pending = useRef<AbortController | null>(null);
  const [connecting, setConnecting] = useState(false);
  const [authorizationUrl, setAuthorizationUrl] = useState('');
  const canConnectMeowPush = isConnectSupported();

  useEffect(() => () => pending.current?.abort(), [notificationMode, data]);

  const connectMeowPush = async () => {
    if (pending.current) return;
    const controller = new AbortController();
    pending.current = controller;
    setConnecting(true);
    try {
      const { pushKey } = await connect({
        application: {
          name: intl.get('青龙面板'),
          description: intl.get('接收青龙面板的系统通知'),
          websiteUrl: deploymentWebsiteUrl(),
          iconUrl: 'https://qn.whyour.cn/logo.png',
        },
        locale: intl.getInitOptions().currentLocale === 'en' ? 'en' : 'zh-CN',
        signal: controller.signal,
        onAuthorizationRequired: ({ url }) => setAuthorizationUrl(url),
      });
      if (!controller.signal.aborted)
        form.setFieldValue('meowpushKey', pushKey);
    } catch {
      if (!controller.signal.aborted)
        message.error(intl.get('连接喵Push 失败，请重试'));
    } finally {
      pending.current = null;
      setConnecting(false);
      setAuthorizationUrl('');
    }
  };

  const handleOk = (values: any) => {
    setLoading(true);
    const { type } = values;
    if (type == 'closed') {
      values.type = '';
    }
    if (type === 'meowpush') {
      values.meowpushGroup = values.meowpushGroup?.trim() || undefined;
      values.meowpushLevel = values.meowpushLevel?.trim() || undefined;
      values.meowpushUrl = values.meowpushUrl?.trim() || undefined;
    }

    request
      .put(`${config.apiPrefix}user/notification`, values)
      .then(({ code, data }) => {
        if (code === 200) {
          message.success(
            values.type ? intl.get('通知发送成功') : intl.get('通知关闭成功'),
          );
        }
      })
      // The HTTP interceptor reports errors. The Axios config contains the key.
      .catch(() => {})
      .finally(() => setLoading(false));
  };

  const notificationModeChange = (value: string) => {
    setNotificationMode(value);
    const _fields = (config.notificationModeMap as any)[value];
    setFields(_fields || []);
  };

  useEffect(() => {
    if (data && data.type) {
      notificationModeChange(data.type);
      form.setFieldsValue({ ...data });
    }
  }, [data]);

  return (
    <div>
      <Form onFinish={handleOk} form={form} layout="vertical">
        <Form.Item
          label={intl.get('通知方式')}
          name="type"
          rules={[{ required: true }]}
          style={{ maxWidth: 400 }}
          initialValue={notificationMode}
        >
          <Select onChange={notificationModeChange} disabled={loading}>
            {config.notificationModes.map((x) => (
              <Option key={x.value} value={x.value}>
                {x.label}
              </Option>
            ))}
          </Select>
        </Form.Item>
        {fields.map((x) => (
          <Form.Item
            key={x.label}
            label={x.title || x.label}
            name={x.label}
            extra={
              <span
                dangerouslySetInnerHTML={{
                  __html:
                    x.label === 'meowpushKey' && !canConnectMeowPush
                      ? intl.get('喵Push 手动配置说明')
                      : x.tip,
                }}
              />
            }
            rules={x.rules || [{ required: x.required }]}
            style={{ maxWidth: 400 }}
          >
            {x.label === 'meowpushKey' && canConnectMeowPush ? (
              <MeowPushKeyField
                disabled={loading || connecting}
                autoSize={{ minRows: 1, maxRows: 5 }}
                placeholder={`${intl.get('请输入')} ${x.title}`}
              >
                <Button
                  disabled={loading}
                  onClick={
                    connecting
                      ? () => pending.current?.abort()
                      : connectMeowPush
                  }
                >
                  {connecting ? intl.get('取消连接') : intl.get('连接喵Push')}
                </Button>
                {authorizationUrl && (
                  <a
                    href={authorizationUrl}
                    target="_blank"
                    rel="noopener noreferrer"
                    style={{ lineHeight: '32px' }}
                  >
                    {intl.get('继续授权')}
                  </a>
                )}
              </MeowPushKeyField>
            ) : x.items ? (
              <Select
                allowClear={x.allowClear}
                placeholder={
                  x.placeholder || `${intl.get('请选择')} ${x.label}`
                }
                disabled={loading}
              >
                {x.items.map((y) => (
                  <Option key={y.value} value={y.value}>
                    {y.label || y.value}
                  </Option>
                ))}
              </Select>
            ) : (
              <Input.TextArea
                disabled={loading || connecting}
                autoSize={{ minRows: 1, maxRows: 5 }}
                placeholder={
                  x.placeholder || `${intl.get('请输入')} ${x.title || x.label}`
                }
              />
            )}
          </Form.Item>
        ))}
        <Button
          type="primary"
          htmlType="submit"
          disabled={loading || connecting}
        >
          {loading ? intl.get('测试中...') : intl.get('保存')}
        </Button>
      </Form>
    </div>
  );
};

export default NotificationSetting;
