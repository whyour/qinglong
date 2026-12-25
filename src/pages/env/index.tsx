import useTableScrollHeight from '@/hooks/useTableScrollHeight';
import { SharedContext } from '@/layouts';
import config from '@/utils/config';
import { request } from '@/utils/http';
import { exportJson } from '@/utils/index';
import {
  CheckCircleOutlined,
  DeleteOutlined,
  EditOutlined,
  PushpinFilled,
  PushpinOutlined,
  StopOutlined,
  UploadOutlined,
} from '@ant-design/icons';
import { PageContainer } from '@ant-design/pro-components/layout';
import { useOutletContext } from '@umijs/max';
import {
  Button,
  Input,
  Modal,
  Space,
  Table,
  TableProps,
  Tag,
  Tooltip,
  Typography,
  Upload,
  UploadProps,
  message,
} from 'antd';
import dayjs from 'dayjs';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { DndProvider, useDrag, useDrop } from 'react-dnd';
import { HTML5Backend } from 'react-dnd-html5-backend';
import intl from 'react-intl-universal';
import Copy from '../../components/copy';
import EditNameModal from './editNameModal';
import './index.less';
import EnvModal, { EnvLabelModal } from './modal';

const { Paragraph } = Typography;
const { Search } = Input;

enum Status {
  '已启用',
  '已禁用',
}

enum StatusColor {
  'success',
  'error',
}

enum OperationName {
  '启用',
  '禁用',
  '置顶',
  '取消置顶',
}

enum OperationPath {
  'enable',
  'disable',
  'pin',
  'unpin',
}

const type = 'DragableBodyRow';

const DragableBodyRow = React.forwardRef<HTMLDivElement, any>(
  (props, forwardedRef) => {
    const { index, envId, moveRow, canMove, className, style, ...restProps } =
      props;
    const [{ isOver, dropClassName }, drop] = useDrop(
      {
        accept: type,
        canDrop: () => canMove,
        collect: (monitor) => {
          const { index: dragIndex } = (monitor.getItem() as any) || {};
          if (dragIndex === index) {
            return {};
          }
          return {
            isOver: canMove && monitor.canDrop() && monitor.isOver(),
            dropClassName:
              dragIndex < index ? ' drop-over-downward' : ' drop-over-upward',
          };
        },
        drop: (item: any) => {
          moveRow(item.index, index, item.envId, envId);
        },
      },
      [canMove, index, envId, moveRow],
    );
    const [, drag] = useDrag(
      {
        type,
        canDrag: () => canMove,
        item: { index, envId },
        collect: (monitor) => ({
          isDragging: monitor.isDragging(),
        }),
      },
      [canMove, index, envId],
    );

    const attach = useCallback(
      (node: HTMLDivElement | null) => {
        drop(drag(node));
        if (typeof forwardedRef === 'function') forwardedRef(node);
        else if (forwardedRef) forwardedRef.current = node;
      },
      [drag, drop, forwardedRef],
    );

    return (
      <div
        ref={attach}
        className={`${className}${isOver ? dropClassName : ''}`}
        style={{ cursor: canMove ? 'move' : undefined, ...style }}
        {...restProps}
      />
    );
  },
);

const virtualRows = { body: { row: DragableBodyRow } };

const Env = () => {
  const { headerStyle, isPhone, theme } = useOutletContext<SharedContext>();
  const columns: any = [
    {
      title: intl.get('序号'),
      width: 80,
      render: (text: string, record: any, index: number) => {
        return <span style={{ cursor: 'text' }}>{index + 1} </span>;
      },
    },
    {
      title: intl.get('名称'),
      dataIndex: 'name',
      key: 'name',
      width: 192,
      sorter: (a: any, b: any) => a.name.localeCompare(b.name),
      render: (text: string, record: any) => {
        return (
          <div style={{ display: 'flex', alignItems: 'center' }}>
            <Tooltip title={text} placement="topLeft">
              <div className="text-ellipsis">{text}</div>
            </Tooltip>
            <Copy text={text} />
          </div>
        );
      },
    },
    {
      title: intl.get('值'),
      dataIndex: 'value',
      key: 'value',
      render: (text: string, record: any) => {
        return (
          <div style={{ display: 'flex', alignItems: 'center' }}>
            <Tooltip title={text} placement="topLeft">
              <div className="text-ellipsis">{text}</div>
            </Tooltip>
            <Copy text={text} />
          </div>
        );
      },
    },
    {
      title: intl.get('备注'),
      dataIndex: 'remarks',
      key: 'remarks',
      width: 144,
      render: (text: string, record: any) => {
        return (
          <Tooltip title={text} placement="topLeft">
            <div className="text-ellipsis">{text}</div>
          </Tooltip>
        );
      },
    },
    {
      title: intl.get('标签'),
      dataIndex: 'labels',
      key: 'labels',
      width: 120,
      render: (labels: string[] | null) => {
        const envLabels = Array.isArray(labels) ? labels : [];
        return (
          <Space size={[4, 4]} wrap>
            {envLabels
              .filter((label) => label)
              .map((label) => (
                <Tag key={label} color="blue">
                  {label}
                </Tag>
              ))}
          </Space>
        );
      },
    },
    {
      title: intl.get('更新时间'),
      dataIndex: 'timestamp',
      key: 'timestamp',
      width: 165,
      ellipsis: {
        showTitle: false,
      },
      sorter: {
        compare: (a: any, b: any) => {
          const updatedAtA = new Date(a.updatedAt || a.timestamp).getTime();
          const updatedAtB = new Date(b.updatedAt || b.timestamp).getTime();
          return updatedAtA - updatedAtB;
        },
      },
      render: (text: string, record: any) => {
        const date = dayjs(record.updatedAt || record.timestamp).format(
          'YYYY-MM-DD HH:mm:ss',
        );
        return (
          <Tooltip
            placement="topLeft"
            title={date}
            trigger={['hover', 'click']}
          >
            <span>{date}</span>
          </Tooltip>
        );
      },
    },
    {
      title: intl.get('状态'),
      key: 'status',
      dataIndex: 'status',
      width: 170,
      filters: [
        {
          text: intl.get('已启用'),
          value: 0,
        },
        {
          text: intl.get('已禁用'),
          value: 1,
        },
      ],
      onFilter: (value: number, record: any) => record.status === value,
      render: (text: string, record: any, index: number) => {
        return (
          <Space size="middle" style={{ cursor: 'text' }}>
            <Tag color={StatusColor[record.status]} style={{ marginRight: 0 }}>
              {intl.get(Status[record.status])}
            </Tag>
            {record.securityBlocked && (
              <Tooltip title={intl.get('名称受限，未注入任务')}>
                <Tag color="warning" style={{ marginRight: 0 }}>
                  {intl.get('名称受限')}
                </Tag>
              </Tooltip>
            )}
          </Space>
        );
      },
    },
    {
      title: intl.get('操作'),
      key: 'action',
      fixed: isPhone ? undefined : 'end',
      width: 160,
      render: (text: string, record: any) => {
        const isPc = !isPhone;
        const isBlockedEnable =
          record.status === Status.已禁用 && record.securityBlocked;
        return (
          <Space size="middle">
            <Tooltip title={isPc ? intl.get('编辑') : ''}>
              <a onClick={() => editEnv(record, index)}>
                <EditOutlined />
              </a>
            </Tooltip>
            <Tooltip
              title={
                isPc
                  ? isBlockedEnable
                    ? intl.get('请先修改环境变量名称')
                    : record.status === Status.已禁用
                    ? intl.get('启用')
                    : intl.get('禁用')
                  : ''
              }
            >
              <a onClick={() => enabledOrDisabledEnv(record)}>
                {record.status === Status.已禁用 ? (
                  <CheckCircleOutlined />
                ) : (
                  <StopOutlined />
                )}
              </a>
            </Tooltip>
            <Tooltip
              title={
                isPc
                  ? record.isPinned === 1
                    ? intl.get('取消置顶')
                    : intl.get('置顶')
                  : ''
              }
            >
              <a onClick={() => pinOrUnpinEnv(record, index)}>
                {record.isPinned === 1 ? (
                  <PushpinFilled />
                ) : (
                  <PushpinOutlined />
                )}
              </a>
            </Tooltip>
            <Tooltip title={isPc ? intl.get('删除') : ''}>
              <a onClick={() => deleteEnv(record)}>
                <DeleteOutlined />
              </a>
            </Tooltip>
          </Space>
        );
      },
    },
  ];
  const [value, setValue] = useState<any[]>([]);
  const [loading, setLoading] = useState(true);
  const [isModalVisible, setIsModalVisible] = useState(false);
  const [isEditNameModalVisible, setIsEditNameModalVisible] = useState(false);
  const [isLabelModalVisible, setIsLabelModalVisible] = useState(false);
  const [editedEnv, setEditedEnv] = useState();
  const [selectedKeys, setSelectedRowIds] = useState<string[]>([]);
  const [searchText, setSearchText] = useState('');
  const [statusFilter, setStatusFilter] = useState<number[]>([]);
  const [sorted, setSorted] = useState(false);
  const [moving, setMoving] = useState(false);
  const [rowsReady, setRowsReady] = useState(false);
  const movePending = useRef(false);
  const searchRef = useRef('');
  const requestSequence = useRef(0);
  const visibleIds = new Set(
    value
      .filter(
        (row) => !statusFilter.length || statusFilter.includes(row.status),
      )
      .map((row) => row.id),
  );
  const selectedRowIds = selectedKeys.filter((id) => visibleIds.has(id));
  useEffect(() => {
    if (selectedRowIds.length !== selectedKeys.length) {
      setSelectedRowIds(selectedRowIds);
    }
  }, [selectedKeys, value, statusFilter]);
  const [importLoading, setImportLoading] = useState(false);
  const tableRef = useRef<HTMLDivElement>(null);
  const tableScrollHeight = useTableScrollHeight(tableRef, 59);

  const getEnvs = () => {
    const sequence = ++requestSequence.current;
    moveContext.current.canMoveRows = false;
    setRowsReady(false);
    setLoading(true);
    return request
      .get(
        `${config.apiPrefix}envs?searchValue=${encodeURIComponent(
          searchRef.current,
        )}`,
      )
      .then(({ code, data }) => {
        if (code === 200 && sequence === requestSequence.current) {
          setValue(data);
          setRowsReady(true);
        }
      })
      .catch(() => {})
      .finally(() => {
        if (sequence === requestSequence.current) setLoading(false);
      });
  };

  const enabledOrDisabledEnv = (record: any) => {
    if (record.status === Status.已禁用 && record.securityBlocked) {
      message.error(intl.get('请先修改环境变量名称'));
      return;
    }
    Modal.confirm({
      title: intl.get('确认操作', {
        operation:
          record.status === Status.已禁用 ? intl.get('启用') : intl.get('禁用'),
      }),
      content: (
        <>
          {intl.get('确认操作对象', {
            operation:
              record.status === Status.已禁用
                ? intl.get('启用')
                : intl.get('禁用'),
            object: 'Env',
          })}{' '}
          <Paragraph
            style={{ wordBreak: 'break-all', display: 'inline' }}
            ellipsis={{ rows: 6, expandable: true }}
            type="warning"
            copyable
          >
            {record.value}
          </Paragraph>{' '}
          {intl.get('吗')}
        </>
      ),
      onOk() {
        request
          .put(
            `${config.apiPrefix}envs/${
              record.status === Status.已禁用 ? 'enable' : 'disable'
            }`,
            [record.id],
          )
          .then(({ code, data }) => {
            if (code === 200) {
              message.success(
                `${
                  record.status === Status.已禁用
                    ? intl.get('启用')
                    : intl.get('禁用')
                }${intl.get('成功')}`,
              );
              const newStatus =
                record.status === Status.已禁用 ? Status.已启用 : Status.已禁用;
              setValue((previous) =>
                previous.map((env) =>
                  env.id === record.id ? { ...env, status: newStatus } : env,
                ),
              );
              getEnvs();
            }
          });
      },
    });
  };

  const addEnv = () => {
    setEditedEnv(null as any);
    setIsModalVisible(true);
  };

  const editEnv = (record: any, index: number) => {
    setEditedEnv(record);
    setIsModalVisible(true);
  };

  const pinOrUnpinEnv = (record: any, index: number) => {
    Modal.confirm({
      title: intl.get('确认操作', {
        operation:
          record.isPinned === 1 ? intl.get('取消置顶') : intl.get('置顶'),
      }),
      content: (
        <>
          {intl.get('确认操作对象', {
            operation:
              record.isPinned === 1 ? intl.get('取消置顶') : intl.get('置顶'),
            object: 'Env',
          })}{' '}
          <Paragraph
            style={{ wordBreak: 'break-all', display: 'inline' }}
            ellipsis={{ rows: 6, expandable: true }}
            type="warning"
            copyable
          >
            {record.name}: {record.value}
          </Paragraph>{' '}
          {intl.get('吗')}
        </>
      ),
      onOk() {
        request
          .put(
            `${config.apiPrefix}envs/${
              record.isPinned === 1 ? 'unpin' : 'pin'
            }`,
            [record.id],
          )
          .then(({ code, data }) => {
            if (code === 200) {
              message.success(
                `${
                  record.isPinned === 1
                    ? intl.get('取消置顶')
                    : intl.get('置顶')
                }${intl.get('成功')}`,
              );
              getEnvs();
            }
          });
      },
    });
  };

  const deleteEnv = (record: any) => {
    Modal.confirm({
      title: intl.get('确认删除'),
      content: (
        <>
          {intl.get('确认删除变量')}{' '}
          <Paragraph
            style={{ wordBreak: 'break-all', display: 'inline' }}
            ellipsis={{ rows: 6, expandable: true }}
            type="warning"
            copyable
          >
            {record.name}: {record.value}
          </Paragraph>{' '}
          {intl.get('吗')}
        </>
      ),
      onOk() {
        request
          .delete(`${config.apiPrefix}envs`, { data: [record.id] })
          .then(({ code, data }) => {
            if (code === 200) {
              message.success(intl.get('删除成功'));
              setValue((previous) =>
                previous.filter((env) => env.id !== record.id),
              );
              getEnvs();
            }
          });
      },
    });
  };

  const handleCancel = (env?: any[]) => {
    setIsModalVisible(false);
    getEnvs();
  };

  const handleEditNameCancel = (env?: any[]) => {
    setIsEditNameModalVisible(false);
    getEnvs();
  };

  const handleLabelCancel = (needUpdate?: boolean) => {
    setIsLabelModalVisible(false);
    if (needUpdate) {
      getEnvs();
    }
  };

  // The server's move API indexes the complete, naturally ordered list.
  const canMoveRows =
    rowsReady &&
    !searchText &&
    !statusFilter.length &&
    !sorted &&
    !loading &&
    !moving;
  const moveContext = useRef({ value, canMoveRows });
  moveContext.current = { value, canMoveRows };

  const moveRow = useCallback(
    (
      dragIndex: number,
      hoverIndex: number,
      dragId: unknown,
      hoverId: unknown,
    ) => {
      const { value: rows, canMoveRows: allowed } = moveContext.current;
      if (
        !allowed ||
        searchRef.current ||
        movePending.current ||
        dragIndex === hoverIndex ||
        !rows[dragIndex] ||
        !rows[hoverIndex] ||
        rows[dragIndex].id !== dragId ||
        rows[hoverIndex].id !== hoverId
      ) {
        return;
      }
      movePending.current = true;
      setMoving(true);
      request
        .put(`${config.apiPrefix}envs/${dragId}/move`, {
          fromIndex: dragIndex,
          toIndex: hoverIndex,
        })
        .then(({ code }) => {
          if (code === 200) return getEnvs();
        })
        .catch(() => {})
        .finally(() => {
          movePending.current = false;
          setMoving(false);
        });
    },
    [],
  );

  const onSelectChange = (selectedIds: any[]) => {
    setSelectedRowIds(selectedIds.filter((id) => visibleIds.has(id)));
  };

  const onTableChange: TableProps<any>['onChange'] = (
    _,
    filters,
    sorter,
    extra,
  ) => {
    const status = (filters.status || []) as number[];
    if (extra.action === 'filter') setSelectedRowIds([]);
    setStatusFilter(status);
    const activeSort = Array.isArray(sorter)
      ? sorter.some((entry) => !!entry.order)
      : !!sorter.order;
    setSorted(activeSort);
    if (status.length || activeSort) moveContext.current.canMoveRows = false;
  };

  const rowSelection = {
    fixed: true,
    columnWidth: 40,
    selectedRowKeys: selectedRowIds,
    onChange: onSelectChange,
  };

  const delEnvs = () => {
    Modal.confirm({
      title: intl.get('确认删除'),
      content: <>{intl.get('确认删除选中的变量吗')}</>,
      onOk() {
        request
          .delete(`${config.apiPrefix}envs`, { data: selectedRowIds })
          .then(({ code, data }) => {
            if (code === 200) {
              message.success(intl.get('批量删除成功'));
              setSelectedRowIds([]);
              getEnvs();
            }
          });
      },
    });
  };

  const operateEnvs = (operationStatus: number) => {
    if (
      operationStatus === 0 &&
      value.some(
        (env) => selectedRowIds.includes(env.id) && env.securityBlocked,
      )
    ) {
      message.error(intl.get('请先修改环境变量名称'));
      return;
    }
    Modal.confirm({
      title: intl.get('确认操作', {
        operation: intl.get(OperationName[operationStatus]),
      }),
      content: (
        <>
          {intl.get('确认批量操作', {
            operation: intl.get(OperationName[operationStatus]),
            object: intl.get('环境变量'),
          })}
        </>
      ),
      onOk() {
        request
          .put(
            `${config.apiPrefix}envs/${OperationPath[operationStatus]}`,
            selectedRowIds,
          )
          .then(({ code, data }) => {
            if (code === 200) {
              getEnvs();
            }
          });
      },
    });
  };

  const exportEnvs = () => {
    const envs = value
      .filter((x) => selectedRowIds.includes(x.id))
      .map((x) => ({
        value: x.value,
        name: x.name,
        remarks: x.remarks,
        labels: x.labels,
      }));
    exportJson('env.json', JSON.stringify(envs));
  };

  const modifyName = () => {
    setIsEditNameModalVisible(true);
  };

  const modifyLabels = () => {
    setIsLabelModalVisible(true);
  };

  const onSearch = (value: string) => {
    const next = value.trim();
    if (next === searchRef.current) {
      if (!rowsReady && !loading) getEnvs();
      return;
    }
    searchRef.current = next;
    ++requestSequence.current;
    moveContext.current.canMoveRows = false;
    setSelectedRowIds([]);
    setValue([]);
    setRowsReady(false);
    setLoading(true);
    setSearchText(next);
  };

  const uploadProps: UploadProps = {
    accept: 'application/json',
    beforeUpload: async (file) => {
      const formData = new FormData();
      formData.append('env', file);
      setImportLoading(true);
      try {
        const { code, data } = await request.post(
          `${config.apiPrefix}envs/upload`,
          formData,
        );

        if (code === 200) {
          message.success(
            `${intl.get('成功上传')}${data.length}${intl.get('个环境变量')}`,
          );
          getEnvs();
        }
        setImportLoading(false);
      } catch (error: any) {
        setImportLoading(false);
      }
      return false;
    },
    fileList: [],
  };

  useEffect(() => {
    getEnvs();
  }, [searchText]);

  return (
    <PageContainer
      className="ql-container-wrapper env-wrapper"
      title={intl.get('环境变量')}
      extra={[
        <Search
          placeholder={intl.get('请输入名称/值/备注')}
          style={{ width: 'auto' }}
          enterButton
          loading={loading}
          onSearch={onSearch}
        />,
        <Upload {...uploadProps}>
          <Button
            type="primary"
            icon={<UploadOutlined />}
            loading={importLoading}
          >
            {intl.get('导入')}
          </Button>
        </Upload>,
        <Button key="2" type="primary" onClick={() => addEnv()}>
          {intl.get('创建变量')}
        </Button>,
      ]}
      header={{
        style: headerStyle,
      }}
    >
      <div ref={tableRef}>
        {selectedRowIds.length > 0 && (
          <div style={{ marginBottom: 16 }}>
            <Button
              type="primary"
              style={{ marginBottom: 5 }}
              onClick={modifyName}
            >
              {intl.get('批量修改变量名称')}
            </Button>
            <Button
              type="primary"
              style={{ marginBottom: 5, marginLeft: 8 }}
              onClick={modifyLabels}
            >
              {intl.get('批量修改标签')}
            </Button>
            <Button
              type="primary"
              style={{ marginBottom: 5, marginLeft: 8 }}
              onClick={delEnvs}
            >
              {intl.get('批量删除')}
            </Button>
            <Button
              type="primary"
              onClick={() => exportEnvs()}
              style={{ marginLeft: 8, marginRight: 8 }}
            >
              {intl.get('批量导出')}
            </Button>
            <Button
              type="primary"
              onClick={() => operateEnvs(0)}
              style={{ marginLeft: 8, marginBottom: 5 }}
            >
              {intl.get('批量启用')}
            </Button>
            <Button
              type="primary"
              onClick={() => operateEnvs(1)}
              style={{ marginLeft: 8, marginRight: 8 }}
            >
              {intl.get('批量禁用')}
            </Button>
            <Button
              type="primary"
              onClick={() => operateEnvs(2)}
              style={{ marginLeft: 8, marginBottom: 5 }}
            >
              {intl.get('批量置顶')}
            </Button>
            <Button
              type="primary"
              onClick={() => operateEnvs(3)}
              style={{ marginLeft: 8, marginRight: 8 }}
            >
              {intl.get('批量取消置顶')}
            </Button>
            <span style={{ marginLeft: 8 }}>
              {intl.get('选中条数', { count: selectedRowIds.length })}
            </span>
          </div>
        )}
        <DndProvider backend={HTML5Backend}>
          <Table
            columns={columns}
            rowSelection={rowSelection}
            pagination={false}
            dataSource={value}
            rowKey="id"
            size="middle"
            scroll={{ x: 1320, y: Math.max(1, tableScrollHeight) }}
            virtual
            components={virtualRows}
            loading={loading}
            onChange={onTableChange}
            onRow={(record: any, index: number | undefined) => {
              return {
                index,
                envId: record.id,
                canMove: canMoveRows,
                moveRow,
              } as any;
            }}
          />
        </DndProvider>
      </div>
      {isModalVisible && (
        <EnvModal handleCancel={handleCancel} env={editedEnv} />
      )}
      {isEditNameModalVisible && (
        <EditNameModal
          handleCancel={handleEditNameCancel}
          ids={selectedRowIds}
        />
      )}
      {isLabelModalVisible && (
        <EnvLabelModal handleCancel={handleLabelCancel} ids={selectedRowIds} />
      )}
    </PageContainer>
  );
};

export default Env;
